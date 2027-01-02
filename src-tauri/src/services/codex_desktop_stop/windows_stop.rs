//! Windows 专用 Stop。只允许在完整观察、批准的 profile、原回合及一次性写许可都相同
//! 时越过写边界。HTTP 不接收以下类型。真实 profile 必须经 G-live-read/write 独立评审。
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering},
    mpsc, Arc,
};
use std::time::Instant;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Scope {
    pub host: String,
    pub pid: u32,
    pub creation: u64,
    pub login: (u32, u64), // session + token AuthenticationId
    pub hwnd: usize,
    pub package: String,
    pub culture: i32,
    pub thread: String,
    pub turn: String,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Profile {
    pub package: &'static str,
    pub culture: i32,
    pub button_id: &'static str,
    pub button_name: &'static str,
    // Only fill if the verified host exposes *active*, immutable, turn-specific
    // ancestor IDs; sidebar/history IDs or a turn-agnostic reusable button are insufficient.
    pub thread_prefix: &'static str,
    pub turn_prefix: &'static str,
}
pub(super) const PRODUCTION: &[Profile] = &[];
type Path = Vec<Vec<i32>>; // complete ordered runtime IDs from target window root to exact element
pub(super) struct Facts {
    pub scope: Scope,
    pub official: bool,
    pub unlocked: bool,
    pub complete: bool,
    pub matches: Vec<Path>, // saturated at two; truncation may not prove uniqueness
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(super) scope: Scope,
    pub(super) path: Path,
}
impl std::fmt::Debug for Candidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VerifiedStopCandidate(<private>)")
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Denied {
    Profile,
    Target,
    Locked,
    NotFound,
    Ambiguous,
    Incomplete,
    Busy,
    Timeout,
    Provider,
}
pub(super) fn profile<'a>(s: &Scope, profiles: &'a [Profile]) -> Result<&'a Profile, Denied> {
    if s.host.trim().is_empty()
        || s.pid == 0
        || s.creation == 0
        || s.hwnd == 0
        || s.login.0 == 0
        || s.login.1 == 0
        || s.thread.trim().is_empty()
        || s.turn.trim().is_empty()
        || s.culture <= 0
    {
        return Err(Denied::Target);
    }
    let mut list = profiles
        .iter()
        .filter(|p| p.package == s.package && p.culture == s.culture);
    let p = list.next().ok_or(Denied::Profile)?;
    if list.next().is_some()
        || p.thread_prefix.is_empty()
        || p.turn_prefix.is_empty()
        || p.turn_prefix.starts_with(p.thread_prefix)
        || p.thread_prefix.starts_with(p.turn_prefix)
        || p.button_id.is_empty()
        || p.button_name.is_empty()
    {
        return Err(Denied::Profile);
    }
    Ok(p)
}
/// Explicit provider booleans only. UIA defaults (in particular offscreen=false) are
/// not observations. VT_BOOL must also be canonical VARIANT_TRUE=-1/VARIANT_FALSE=0.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ButtonProperty {
    Enabled,
    Offscreen,
    InvokeAvailable,
}
pub(super) fn required_bool(raw: Option<i16>) -> Result<bool, Denied> {
    match raw {
        Some(0) => Ok(false),
        Some(-1) => Ok(true),
        _ => Err(Denied::Incomplete),
    }
}
pub(super) fn required_button_flags(
    mut query: impl FnMut(ButtonProperty, bool) -> Result<Option<i16>, Denied>,
) -> Result<(bool, bool, bool, bool), Denied> {
    let enabled = required_bool(query(ButtonProperty::Enabled, true)?)?;
    let visible = !required_bool(query(ButtonProperty::Offscreen, true)?)?;
    let invocable = required_bool(query(ButtonProperty::InvokeAvailable, true)?)?;
    Ok((true, enabled, visible, invocable))
}

/// A successful complete sample includes a final identity check. A failed sample
/// may be locked, unreachable or stale; it cannot assert either current state.
pub(super) fn probe_final_identity<T>(frame: &Result<T, Denied>) -> Option<bool> {
    frame.as_ref().ok().map(|_| true)
}
// Probe equalities deliberately separate the leaf runtime identity from its raw parent chain.
pub(super) fn compare_element_path(before: &[Vec<i32>], now: &[Vec<i32>]) -> Option<(bool, bool)> {
    let (old_leaf, old_parents) = before.split_last()?;
    let (new_leaf, new_parents) = now.split_last()?;
    Some((old_leaf == new_leaf, old_parents == new_parents))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LoadedWitness {
    pub thread: String,
    pub turn: String,
}
#[derive(Default)]
pub(super) struct LoadedAnchorScan {
    thread: Option<(String, Path)>,
    turn: Option<(String, Path)>,
}
impl LoadedAnchorScan {
    pub(super) fn observes(profile: &Profile, id: &str) -> bool {
        id.starts_with(profile.thread_prefix) || id.starts_with(profile.turn_prefix)
    }
    /// Only an independently reviewed *active* namespace may be used. A hidden,
    /// duplicated, absent or disjoint witness does not prove the loaded window.
    pub(super) fn observe(
        &mut self,
        p: &Profile,
        id: &str,
        path: &[Vec<i32>],
        visible: bool,
    ) -> Result<(), Denied> {
        let (slot, value) = if let Some(v) = id.strip_prefix(p.thread_prefix) {
            (&mut self.thread, v)
        } else if let Some(v) = id.strip_prefix(p.turn_prefix) {
            (&mut self.turn, v)
        } else {
            return Ok(());
        };
        if !visible || value.trim().is_empty() || path.is_empty() {
            return Err(Denied::Target);
        }
        if slot.is_some() {
            return Err(Denied::Ambiguous);
        }
        *slot = Some((value.into(), path.to_vec()));
        Ok(())
    }
    pub(super) fn witness(&self) -> Result<LoadedWitness, Denied> {
        let Some(((thread, t), (turn, u))) = self.thread.as_ref().zip(self.turn.as_ref()) else {
            return Err(Denied::Target);
        };
        if u.len() <= t.len() || !u.starts_with(t) {
            return Err(Denied::Target);
        }
        Ok(LoadedWitness {
            thread: thread.clone(),
            turn: turn.clone(),
        })
    }
}

pub(super) struct WindowWitness {
    pub hwnd: usize,
    pub loaded: Option<LoadedWitness>,
}
pub(super) fn unique_loaded_window(scope: &Scope, all: &[WindowWitness]) -> Result<(), Denied> {
    let mut seen = std::collections::HashSet::new();
    for w in all {
        if w.hwnd == 0 || !seen.insert(w.hwnd) {
            return Err(Denied::Ambiguous);
        }
        let a = w.loaded.as_ref().ok_or(Denied::Target)?;
        if a.thread.trim().is_empty() || a.turn.trim().is_empty() {
            return Err(Denied::Target);
        }
        if w.hwnd == scope.hwnd {
            if a.thread != scope.thread || a.turn != scope.turn {
                return Err(Denied::Target);
            }
        } else if a.thread == scope.thread || a.turn == scope.turn {
            return Err(Denied::Ambiguous);
        }
    }
    if !seen.contains(&scope.hwnd) {
        return Err(Denied::Target);
    }
    Ok(())
}

pub(super) struct Control<'a> {
    pub button: bool,
    pub enabled: bool,
    pub visible: bool,
    pub invocable: bool,
    pub id: &'a str,
    pub name: &'a str,
    pub ancestor_ids: &'a [&'a str],
}
pub(super) fn matches_control(scope: &Scope, p: &Profile, c: Control<'_>) -> bool {
    // Reject stale/sibling/ambiguous ancestor witnesses. Exactly one thread and turn namespace
    // must be present on the raw parent chain, in that order, with *exact* expected IDs.
    let mut seen = (false, false);
    for id in c.ancestor_ids {
        if let Some(thread) = id.strip_prefix(p.thread_prefix) {
            if seen.0 || seen.1 || thread != scope.thread {
                return false;
            }
            seen.0 = true;
        }
        if let Some(turn) = id.strip_prefix(p.turn_prefix) {
            if !seen.0 || seen.1 || turn != scope.turn {
                return false;
            }
            seen.1 = true;
        }
    }
    seen == (true, true)
        && c.button
        && c.enabled
        && c.visible
        && c.invocable
        && c.id == p.button_id
        && c.name == p.button_name
}
pub(super) fn freeze(scope: &Scope, f: &Facts, profiles: &[Profile]) -> Result<Candidate, Denied> {
    profile(scope, profiles)?;
    if !f.official || f.scope != *scope {
        return Err(Denied::Target);
    }
    if !f.unlocked {
        return Err(Denied::Locked);
    }
    if !f.complete {
        return Err(Denied::Incomplete);
    }
    match f.matches.as_slice() {
        [] => Err(Denied::NotFound),
        [path] if path.len() >= 2 && path.iter().all(|x| !x.is_empty()) => Ok(Candidate {
            scope: scope.clone(),
            path: path.clone(),
        }),
        [_] => Err(Denied::Target),
        _ => Err(Denied::Ambiguous),
    }
}
// Pending→Entered and Pending→Cancelled compete for the same atomic. The timeout caller can
// prove zero future writes ONLY when Cancelled wins. Entered means may-have-acted even if
// the provider hangs forever or returns an error. A claimed worker is never recycled on timeout.
#[derive(Default)]
pub(crate) struct Boundary {
    phase: AtomicU8,
    done: AtomicBool,
}
impl Boundary {
    #[cfg(any(test, feature = "codex-ordinary-native"))]
    fn start(&self, d: Instant) -> bool {
        Instant::now() < d
            && self
                .phase
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }
    pub(crate) fn cancel_before_call(&self) {
        let _ = self
            .phase
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
    }
    #[cfg(any(test, feature = "codex-ordinary-native"))]
    pub(crate) fn may_have_acted(&self) -> bool {
        self.phase.load(Ordering::Acquire) == 1
    }
    #[cfg(any(test, feature = "codex-ordinary-native"))]
    pub(crate) fn finished(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
}
#[cfg(any(test, feature = "codex-ordinary-native"))]
pub(super) fn admit(
    c: &Candidate,
    f: &Facts,
    profiles: &[Profile],
    b: &Boundary,
    d: Instant,
    permit: impl FnOnce() -> bool,
    invoke: impl FnOnce(),
) {
    if freeze(&c.scope, f, profiles).as_ref() == Ok(c) && permit() && b.start(d) {
        invoke();
    }
}
/// An admitted worker may expire after releasing the short auth/facts locks.
/// Never invoke on that path; the entered guard is retained until the actual
/// call returns (or until this conservative no-op closes it). Its existence
/// alone does not constitute native acceptance.
#[cfg(any(test, feature = "codex-ordinary-native"))]
pub(super) fn invoke_guarded<T>(
    authorized: bool,
    entered: Option<T>,
    deadline: Instant,
    invoke: impl FnOnce(),
) {
    if authorized && entered.is_some() && Instant::now() < deadline {
        invoke();
    }
    drop(entered);
}

#[derive(Default)]
pub(super) struct Slot {
    held: AtomicBool,
}
impl Slot {
    pub(super) fn run<R: Send + 'static>(
        self: &Arc<Self>,
        d: Instant,
        b: Arc<Boundary>,
        job: impl FnOnce(&Boundary) -> Result<R, Denied> + Send + 'static,
    ) -> Result<R, Denied> {
        if Instant::now() >= d {
            b.cancel_before_call();
            b.done.store(true, Ordering::Release);
            return Err(Denied::Timeout);
        }
        if self
            .held
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            b.cancel_before_call();
            b.done.store(true, Ordering::Release);
            return Err(Denied::Busy);
        }
        let slot = self.clone();
        let shared = b.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        if std::thread::Builder::new()
            .name("codex-stop239".into())
            .spawn(move || {
                struct Guard(Arc<Boundary>, Arc<Slot>);
                impl Drop for Guard {
                    fn drop(&mut self) {
                        self.0.cancel_before_call();
                        self.0.done.store(true, Ordering::Release);
                        self.1.held.store(false, Ordering::Release);
                    }
                }
                let g = Guard(shared, slot);
                let result = if Instant::now() < d {
                    job(&g.0)
                } else {
                    Err(Denied::Timeout)
                };
                drop(g);
                let _ = tx.send(result);
            })
            .is_err()
        {
            self.held.store(false, Ordering::Release);
            b.cancel_before_call();
            b.done.store(true, Ordering::Release);
            return Err(Denied::Provider);
        }
        rx.recv_timeout(d.saturating_duration_since(Instant::now()))
            .map_err(|e| {
                b.cancel_before_call();
                match e {
                    mpsc::RecvTimeoutError::Timeout => Denied::Timeout,
                    mpsc::RecvTimeoutError::Disconnected => Denied::Provider,
                }
            })?
    }
}
// Shared by the real COM raw walker and injected fixtures. A matching prefix is
// never a complete scan: any failed sibling read, stale element, cycle, cap or timeout aborts.
pub(super) trait Topology {
    type Node;
    fn runtime(&mut self, n: &Self::Node) -> Result<Vec<i32>, Denied>;
    fn child(&mut self, n: &Self::Node) -> Result<Option<Self::Node>, Denied>;
    fn sibling(&mut self, n: &Self::Node) -> Result<Option<Self::Node>, Denied>;
    fn enter(&mut self, n: &Self::Node, path: &[Vec<i32>]) -> Result<(), Denied>;
    fn leave(&mut self);
}
pub(super) fn walk_complete<T: Topology>(
    tree: &mut T,
    root: T::Node,
    d: Instant,
    depth: usize,
    nodes: usize,
) -> Result<(), Denied> {
    struct Walk {
        d: Instant,
        depth: usize,
        nodes: usize,
        seen: std::collections::HashSet<Vec<i32>>,
        path: Path,
    }
    impl Walk {
        fn visit<T: Topology>(&mut self, t: &mut T, n: &T::Node) -> Result<(), Denied> {
            if Instant::now() >= self.d {
                return Err(Denied::Timeout);
            }
            if self.path.len() > self.depth || self.seen.len() >= self.nodes {
                return Err(Denied::Incomplete);
            }
            let r = t.runtime(n)?;
            if r.is_empty() || !self.seen.insert(r.clone()) {
                return Err(Denied::Incomplete);
            }
            self.path.push(r);
            t.enter(n, &self.path)?;
            let mut next = t.child(n)?;
            while let Some(c) = next {
                self.visit(t, &c)?;
                if Instant::now() >= self.d {
                    return Err(Denied::Timeout);
                }
                next = t.sibling(&c)?;
            }
            t.leave();
            self.path.pop();
            Ok(())
        }
    }
    Walk {
        d,
        depth,
        nodes,
        seen: Default::default(),
        path: Vec::new(),
    }
    .visit(tree, &root)
}
#[cfg(test)]
#[path = "windows_stop_tests.rs"]
mod tests;
