//! Device-private Stop confirmation tickets. GET never mutates the action ledger;
//! tickets are process-local nonces, not authentication or permission credentials.
use super::windows_route::{FrozenStop, StopRoute, StopTarget};
use super::StopEscapeChannel;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TTL: Duration = Duration::from_secs(15);
const MAX_TICKETS: usize = 512;
const MAX_PER_DEVICE: usize = 128;

#[derive(Clone)]
pub(crate) struct Ticket {
    frozen: FrozenStop,
    channel: StopEscapeChannel,
    expires: Instant,
    token: String,
    read_reference: String,
    spent: Option<Spent>,
}
#[derive(Clone)]
struct Spent {
    cohort: String,
    attempt_id: Option<String>,
}
impl Ticket {
    pub fn is_live(&self) -> bool {
        Instant::now() < self.expires
    }
    pub fn deadline(&self) -> Instant {
        self.expires
    }
    pub fn frozen(&self) -> &FrozenStop {
        &self.frozen
    }
    /// Current status, not a stale snapshot. Missing, expired or contended is
    /// conservatively spent, never permission to run another attempt.
    pub fn was_spent(&self) -> bool {
        cache()
            .try_lock()
            .ok()
            .and_then(|c| entry_at(&c, self, Instant::now()).map(|t| t.spent.is_some()))
            .unwrap_or(true)
    }
    /// The authenticated duplicate may read this exact prior attempt, never the
    /// later attempt that replaced a known-zero row. Unspent tickets scoped to a
    /// target may also read that target's existing attempt.
    pub fn may_read_attempt(&self, attempt_id: &str) -> bool {
        cache()
            .try_lock()
            .ok()
            .is_some_and(|c| may_read_at(&c, self, attempt_id, Instant::now()))
    }
    /// Bind only the winning nonce's cohort after a successful durable claim,
    /// before handing off to a worker. A sibling cannot rebind the old cohort.
    pub fn bind_attempt(&self, attempt_id: &str) -> bool {
        match cache().lock() {
            Ok(mut cache) => bind_at(&mut cache, self, attempt_id),
            Err(_) => false,
        }
    }
    /// Called only within the authorized final SQLite claim gate, before commit.
    /// A failed commit leaves this confirmation spent (a new confirmation is
    /// required). Keep the marker through original expiry even after zero-write
    /// cleanup removes the durable attempt. Never wait on the cache in a write gate.
    pub fn consume_once(&self) -> bool {
        match cache().try_lock() {
            Ok(mut cache) => consume_at(&mut cache, self, Instant::now()),
            Err(_) => false,
        }
    }
    pub fn matches_route(&self, route: &StopRoute) -> bool {
        self.spent.is_none()
            && self.is_live()
            && match route {
                StopRoute::Ipc(target) => {
                    self.channel == StopEscapeChannel::DesktopIpc && target == &self.frozen
                }
                StopRoute::WindowsNarrow(target) => {
                    self.channel == StopEscapeChannel::NarrowUiStop && target == &self.frozen
                }
                StopRoute::Unavailable(_) => false,
            }
    }
}
type Cache = HashMap<String, Ticket>;
fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hex_prefix128(bytes: &[u8]) -> String {
    bytes[..16].iter().map(|b| format!("{b:02x}")).collect()
}

// Public scope commitment, not authentication. The first half is independent
// of other issued references; the second half binds it to the exact caller and
// target even after an entry expires or the host restarts. Length prefixes keep
// scope component boundaries unambiguous. A caller can synthesize a reference
// for its own scope, but the witness then only says that reference cannot
// admit a dispatch there; it confers no write rights or historical identity.
fn reference_scope_tag(frozen: &FrozenStop, prefix: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"tuvis-stop-read-scope-v1");
    for part in [
        frozen.device.as_str(),
        frozen.host.as_str(),
        frozen.session.as_str(),
        frozen.thread.as_str(),
        frozen.turn.as_str(),
        prefix,
    ] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    hex_prefix128(&digest.finalize())
}

fn reference_matches_scope(frozen: &FrozenStop, reference: &str) -> bool {
    if reference.len() != 64
        || !reference
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return false;
    }
    let (prefix, tag) = reference.split_at(32);
    tag == reference_scope_tag(frozen, prefix)
}

fn issue_at(
    cache: &mut Cache,
    frozen: FrozenStop,
    channel: StopEscapeChannel,
    now: Instant,
    unix_ms: i64,
) -> Option<StopTarget> {
    if channel == StopEscapeChannel::None {
        return None;
    }
    cache.retain(|_, ticket| ticket.expires > now);
    // Never evict a still-live confirmation to make room for another device.
    if cache.len() >= MAX_TICKETS
        || cache
            .values()
            .filter(|t| t.frozen.device == frozen.device)
            .count()
            >= MAX_PER_DEVICE
    {
        return None;
    }
    let token = format!("{:032x}", rand::random::<u128>());
    if cache.contains_key(&token) {
        return None;
    }
    let generation_digest = Sha256::digest(frozen.generation.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    // Domain separate the recovery reference from the unpredictable write
    // nonce. The reference cannot be used to construct its bearer token.
    let prefix = hex_prefix128(&Sha256::digest(
        format!("tuvis-stop-read-v1:{token}").as_bytes(),
    ));
    let read_reference = format!("{prefix}{}", reference_scope_tag(&frozen, &prefix));
    let dto = StopTarget {
        host_id: frozen.host.clone(),
        session_id: frozen.session.clone(),
        turn_id: frozen.turn.clone(),
        channel,
        generation_digest,
        token: token.clone(),
        read_reference: read_reference.clone(),
        expires_at_ms: unix_ms.checked_add(TTL.as_millis() as i64)?,
    };
    cache.insert(
        token.clone(),
        Ticket {
            frozen,
            channel,
            expires: now.checked_add(TTL)?,
            token,
            read_reference,
            spent: None,
        },
    );
    Some(dto)
}

/// Called under the same DeviceStore lock as claim, after checking the original turn's
/// ledger and the whole thread's hold. Absence alone is not evidence.
pub(crate) fn past_reference_witness(frozen: &FrozenStop, previous: &str) -> Option<String> {
    let cache = cache().try_lock().ok()?;
    past_reference_at(&cache, frozen, Some(previous), Instant::now())
}

/// Only non-authorizing references that already existed when the phone reported its
/// corrupt local record could have belonged to that record. Later GETs must neither
/// extend the recovery nor lose their own confirmations.
struct DamagedCheck {
    scope: [String; 3],
    original: std::collections::HashSet<String>,
    until: Instant,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DamagedRead {
    Clear,
    Pending(String),
    Unavailable,
}

pub(crate) fn check_damaged_scope(
    device: &str,
    host: &str,
    session: &str,
    previous: Option<&str>,
) -> DamagedRead {
    static CHECKS: OnceLock<Mutex<HashMap<String, DamagedCheck>>> = OnceLock::new();
    let Ok(tickets) = cache().try_lock() else {
        return DamagedRead::Unavailable;
    };
    let Ok(mut checks) = CHECKS.get_or_init(Default::default).try_lock() else {
        return DamagedRead::Unavailable;
    };
    let scope = [device.to_owned(), host.to_owned(), session.to_owned()];
    let now = Instant::now();
    checks.retain(|_, c| c.until > now);
    let live = || {
        tickets.values().filter(|t| {
            t.expires > now
                && t.spent.is_none()
                && t.frozen.device == device
                && t.frozen.host == host
                && t.frozen.session == session
                && t.frozen.thread == session
        })
    };
    if let Some((id, check)) = previous
        .and_then(|id| checks.get_key_value(id))
        .filter(|(_, c)| c.scope == scope)
    {
        return if live().any(|t| check.original.contains(&t.read_reference)) {
            DamagedRead::Pending(id.clone())
        } else {
            DamagedRead::Clear
        };
    }
    let original: std::collections::HashSet<_> = live().map(|t| t.read_reference.clone()).collect();
    if original.is_empty() {
        return DamagedRead::Clear;
    }
    // Correlation records expire without releasing any actual ticket or durable hold.
    // A lost or foreign reference starts from the *current* set, never from an empty set.
    if checks.len() >= 256 || checks.values().filter(|c| c.scope[0] == device).count() >= 32 {
        return DamagedRead::Unavailable;
    }
    let id = format!("r:{:032x}", rand::random::<u128>());
    if checks.contains_key(&id) {
        return DamagedRead::Unavailable;
    }
    checks.insert(
        id.clone(),
        DamagedCheck {
            scope,
            original,
            until: now + Duration::from_secs(90),
        },
    );
    DamagedRead::Pending(id)
}
fn past_reference_at(
    cache: &Cache,
    frozen: &FrozenStop,
    previous: Option<&str>,
    now: Instant,
) -> Option<String> {
    previous
        .filter(|reference| reference_matches_scope(frozen, reference))
        .filter(|reference| {
            // A reference from another scope never reaches this lookup, even
            // after it has been pruned. Still check an extant record's identity
            // before pruning. A missing record cannot admit
            // with lookup or consume_once; an extant same-scope record must
            // have expired by Instant or already have been irreversibly spent.
            cache
                .values()
                .find(|e| e.read_reference == *reference)
                .is_none_or(|e| {
                    e.frozen.device == frozen.device
                        && same_target(&e.frozen, frozen)
                        && (e.expires <= now || e.spent.is_some())
                })
        })
        .map(str::to_owned)
}

/// A recovery read only attests the old reference cannot admit a future Stop
/// for this authenticated caller and exact newly observed target. A scope tag
/// allows rejection of mismatched references even when entries have been pruned.
/// Never infer an absent reference was previously issued: it may have expired,
/// been pruned, been synthesized, or come from an earlier process. The client must bind
/// the reply to its original saved scope. The caller holds DeviceStore and
/// has checked there is neither a dedicated hold nor an exact turn tombstone.
/// Observe non-admissibility and mint the new confirmation under one cache
/// lock; the real claim consumes its old nonce under the same lock ordering.
fn issue_with_previous_at(
    cache: &mut Cache,
    frozen: FrozenStop,
    channel: StopEscapeChannel,
    previous: Option<&str>,
    now: Instant,
    unix_ms: i64,
) -> Option<(StopTarget, Option<String>)> {
    let witness = past_reference_at(cache, &frozen, previous, now);
    let target = issue_at(cache, frozen, channel, now, unix_ms)?;
    // Never describe the very confirmation just issued as non-admissible,
    // including in the negligible event of a random nonce collision.
    if witness.as_ref() == Some(&target.read_reference) {
        return Some((target, None));
    }
    Some((target, witness))
}

pub(crate) fn issue_with_previous(
    frozen: FrozenStop,
    channel: StopEscapeChannel,
    previous: Option<&str>,
) -> Option<(StopTarget, Option<String>)> {
    let unix_ms = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    let mut cache = cache().lock().ok()?;
    issue_with_previous_at(
        &mut cache,
        frozen,
        channel,
        previous,
        Instant::now(),
        unix_ms,
    )
}

#[cfg(test)]
fn issue(frozen: FrozenStop, channel: StopEscapeChannel) -> Option<StopTarget> {
    issue_with_previous(frozen, channel, None).map(|(target, _)| target)
}

// Model expiry (not wall-clock time) without sleeping the HTTP fixture. Same
// cache/entry validity checks as production; no test change to durable rows.
#[cfg(test)]
pub(crate) fn expire_reference_for_test(reference: &str) {
    let mut cache = cache().lock().unwrap();
    let entry = cache
        .values_mut()
        .find(|e| e.read_reference == reference)
        .unwrap();
    entry.expires = Instant::now();
}

fn same_target(a: &FrozenStop, b: &FrozenStop) -> bool {
    a.host == b.host && a.session == b.session && a.thread == b.thread && a.turn == b.turn
}
fn entry_at<'a>(cache: &'a Cache, view: &Ticket, now: Instant) -> Option<&'a Ticket> {
    let entry = cache.get(&view.token)?;
    (entry.expires > now
        && entry.expires == view.expires
        && entry.frozen == view.frozen
        && entry.channel == view.channel)
        .then_some(entry)
}
/// Atomically retire all confirmations already issued for this stable target.
/// This prevents a delayed request from the other device or route from being
/// admitted after the known-zero cleanup. Distinct targets remain independent.
fn consume_at(cache: &mut Cache, view: &Ticket, now: Instant) -> bool {
    if !entry_at(cache, view, now).is_some_and(|t| t.spent.is_none()) || view.spent.is_some() {
        return false;
    }
    for entry in cache.values_mut() {
        if entry.expires > now && entry.spent.is_none() && same_target(&entry.frozen, &view.frozen)
        {
            entry.spent = Some(Spent {
                cohort: view.token.clone(),
                attempt_id: None,
            });
        }
    }
    true
}
fn bind_at(cache: &mut Cache, view: &Ticket, attempt_id: &str) -> bool {
    let Some(entry) = cache.get(&view.token) else {
        return false;
    };
    if attempt_id.is_empty()
        || entry.expires != view.expires
        || entry.frozen != view.frozen
        || entry.channel != view.channel
        || !entry.spent.as_ref().is_some_and(|s| {
            s.cohort == view.token && s.attempt_id.as_deref().is_none_or(|a| a == attempt_id)
        })
    {
        return false;
    }
    // Validate the entire cohort before updating it; never overwrite previously
    // bound evidence or attach another target to this claim.
    if cache.values().any(|e| {
        e.spent.as_ref().is_some_and(|s| {
            s.cohort == view.token
                && (!same_target(&e.frozen, &view.frozen)
                    || s.attempt_id.as_deref().is_some_and(|a| a != attempt_id))
        })
    }) {
        return false;
    }
    for entry in cache.values_mut() {
        if let Some(spent) = entry.spent.as_mut().filter(|s| s.cohort == view.token) {
            spent.attempt_id = Some(attempt_id.to_owned());
        }
    }
    true
}
fn may_read_at(cache: &Cache, view: &Ticket, attempt_id: &str, now: Instant) -> bool {
    !attempt_id.is_empty()
        && entry_at(cache, view, now).is_some_and(|t| {
            t.spent
                .as_ref()
                .is_none_or(|s| s.attempt_id.as_deref() == Some(attempt_id))
        })
}
fn lookup_at(
    cache: &Cache,
    token: &str,
    device: &str,
    host: &str,
    session: &str,
    turn: &str,
    now: Instant,
) -> Result<Ticket, &'static str> {
    let ticket = cache.get(token).ok_or("stop_target_token_invalid")?;
    let f = ticket.frozen();
    if ticket.expires <= now
        || f.device != device
        || f.host != host
        || f.session != session
        || f.thread != session
        || f.turn != turn
    {
        return Err("stop_target_token_invalid");
    }
    Ok(ticket.clone())
}
pub(crate) fn lookup(
    token: &str,
    device: &str,
    host: &str,
    session: &str,
    turn: &str,
) -> Result<Ticket, &'static str> {
    let cache = cache().lock().map_err(|_| "stop_state_busy")?;
    lookup_at(&cache, token, device, host, session, turn, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frozen(device: &str) -> FrozenStop {
        FrozenStop {
            device: device.into(),
            host: "host".into(),
            session: "thread".into(),
            thread: "thread".into(),
            turn: "turn".into(),
            generation: "generation".into(),
        }
    }
    #[test]
    fn stop239_ticket_never_changes_scope_route_or_generation() {
        let mut cache = Cache::new();
        let now = Instant::now();
        let f = frozen("d1");
        let a = issue_at(&mut cache, f.clone(), StopEscapeChannel::DesktopIpc, now, 0).unwrap();
        let b = issue_at(&mut cache, f.clone(), StopEscapeChannel::DesktopIpc, now, 1).unwrap();
        assert_ne!(a.token, b.token);
        assert_eq!(a.generation_digest, b.generation_digest);
        assert_eq!(a.expires_at_ms, 15_000);
        let old = lookup_at(&cache, &a.token, "d1", "host", "thread", "turn", now).unwrap();
        assert!(old.matches_route(&StopRoute::Ipc(f.clone())));
        assert!(!old.matches_route(&StopRoute::WindowsNarrow(f.clone())));
        let mut changed = f;
        changed.generation += "2";
        assert!(!old.matches_route(&StopRoute::Ipc(changed)));
        for (dev, host, sid, turn) in [
            ("d2", "host", "thread", "turn"),
            ("d1", "host2", "thread", "turn"),
            ("d1", "host", "thread2", "turn"),
            ("d1", "host", "thread", "turn2"),
        ] {
            assert!(lookup_at(&cache, &a.token, dev, host, sid, turn, now).is_err());
        }
        assert!(lookup_at(&cache, &a.token, "d1", "host", "thread", "turn", now + TTL).is_err());
    }
    #[test]
    fn stop239_known_zero_requires_new_explicit_confirmation() {
        let mut cache = Cache::new();
        let now = Instant::now();
        let f = frozen("d1");
        let first = issue_at(&mut cache, f.clone(), StopEscapeChannel::DesktopIpc, now, 0).unwrap();
        // Unrelated caller cannot get a ticket view or burn it.
        assert!(lookup_at(&cache, &first.token, "d2", "host", "thread", "turn", now).is_err());
        let a = lookup_at(&cache, &first.token, "d1", "host", "thread", "turn", now).unwrap();
        let other = a.clone();
        assert!(a.matches_route(&StopRoute::Ipc(f.clone())));
        assert!(consume_at(&mut cache, &a, now));
        // Durable attempt could have been removed after proven zero. Original
        // cache entries remain spent regardless of the SQLite row's lifetime.
        assert!(!consume_at(&mut cache, &other, now));
        let replay = lookup_at(&cache, &first.token, "d1", "host", "thread", "turn", now).unwrap();
        assert!(replay.spent.is_some());
        assert!(!replay.matches_route(&StopRoute::Ipc(f.clone())));
        assert!(!consume_at(&mut cache, &replay, now));
        let next = issue_at(&mut cache, f.clone(), StopEscapeChannel::DesktopIpc, now, 1).unwrap();
        let new = lookup_at(&cache, &next.token, "d1", "host", "thread", "turn", now).unwrap();
        assert!(new.spent.is_none());
        assert!(consume_at(&mut cache, &new, now));
        assert!(!consume_at(&mut cache, &new, now + TTL));
    }
    #[test]
    fn stop239_spent_siblings_cannot_read_or_rebind_later_attempt() {
        let mut cache = Cache::new();
        let now = Instant::now();
        let first = issue_at(
            &mut cache,
            frozen("d1"),
            StopEscapeChannel::DesktopIpc,
            now,
            0,
        )
        .unwrap();
        let mut other = frozen("d2");
        other.generation = "another-route".into();
        let sibling = issue_at(&mut cache, other, StopEscapeChannel::NarrowUiStop, now, 0).unwrap();
        let mut distinct = frozen("d2");
        distinct.turn = "another-turn".into();
        let third = issue_at(&mut cache, distinct, StopEscapeChannel::DesktopIpc, now, 0).unwrap();
        let a = lookup_at(&cache, &first.token, "d1", "host", "thread", "turn", now).unwrap();
        let b = lookup_at(&cache, &sibling.token, "d2", "host", "thread", "turn", now).unwrap();
        let c = lookup_at(
            &cache,
            &third.token,
            "d2",
            "host",
            "thread",
            "another-turn",
            now,
        )
        .unwrap();
        assert!(consume_at(&mut cache, &a, now));
        assert!(!consume_at(&mut cache, &b, now));
        assert!(!may_read_at(&cache, &a, "old-attempt", now));
        assert!(!bind_at(&mut cache, &b, "bad-attempt"));
        assert!(bind_at(&mut cache, &a, "old-attempt"));
        assert!(may_read_at(&cache, &a, "old-attempt", now));
        assert!(may_read_at(&cache, &b, "old-attempt", now));
        assert!(!may_read_at(&cache, &a, "new-attempt", now));
        assert!(!may_read_at(&cache, &b, "new-attempt", now));
        assert!(!bind_at(&mut cache, &a, "new-attempt"));
        // Distinct target remains independent and freshly issued ticket for
        // original target after proven-zero cleanup can form its own cohort.
        assert!(consume_at(&mut cache, &c, now));
        let new = issue_at(
            &mut cache,
            frozen("d1"),
            StopEscapeChannel::DesktopIpc,
            now,
            1,
        )
        .unwrap();
        let d = lookup_at(&cache, &new.token, "d1", "host", "thread", "turn", now).unwrap();
        assert!(consume_at(&mut cache, &d, now));
        assert!(bind_at(&mut cache, &d, "new-attempt"));
        assert!(may_read_at(&cache, &d, "new-attempt", now));
        assert!(!may_read_at(&cache, &a, "new-attempt", now));
        assert!(!may_read_at(&cache, &b, "new-attempt", now));
        assert!(!may_read_at(&cache, &d, "old-attempt", now));
    }
    #[test]
    fn stop239_two_concurrent_confirmations_grant_only_one_nonce_admission() {
        let ticket = issue(frozen("stop239-concurrent"), StopEscapeChannel::DesktopIpc).unwrap();
        let t1 = lookup(
            &ticket.token,
            "stop239-concurrent",
            "host",
            "thread",
            "turn",
        )
        .unwrap();
        let t2 = lookup(
            &ticket.token,
            "stop239-concurrent",
            "host",
            "thread",
            "turn",
        )
        .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let run = |t: Ticket| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                t.consume_once()
            })
        };
        let a = run(t1);
        let b = run(t2);
        let winners = usize::from(a.join().unwrap()) + usize::from(b.join().unwrap());
        assert_eq!(winners, 1, "exactly one cache claim");
        let t = lookup(
            &ticket.token,
            "stop239-concurrent",
            "host",
            "thread",
            "turn",
        )
        .unwrap();
        assert!(t.was_spent());
        assert!(!t.consume_once());
    }
    #[test]
    fn stop239_recovery_reference_is_caller_scoped_and_requires_expired_or_spent() {
        let mut cache = Cache::new();
        let now = Instant::now();
        let channel = StopEscapeChannel::DesktopIpc;
        let f = frozen("d1");
        let first = issue_at(&mut cache, f.clone(), channel, now, 0).unwrap();
        let previous = &first.read_reference;
        assert_ne!(&first.token, previous);
        assert!(lookup_at(&cache, previous, "d1", "host", "thread", "turn", now).is_err());
        // A future wall stamp does not expire an Instant ticket.
        assert!(issue_with_previous_at(
            &mut cache,
            f.clone(),
            channel,
            Some(previous),
            now,
            100_000
        )
        .unwrap()
        .1
        .is_none());
        assert!(
            issue_with_previous_at(&mut cache, frozen("d2"), channel, Some(previous), now, 0)
                .unwrap()
                .1
                .is_none()
        );
        let mut other = f.clone();
        other.host = "new-host".into();
        assert!(
            issue_with_previous_at(&mut cache, other, channel, Some(previous), now, 0)
                .unwrap()
                .1
                .is_none()
        );
        let mut other = f.clone();
        other.turn = "new-turn".into();
        assert!(
            issue_with_previous_at(&mut cache, other, channel, Some(previous), now, 0)
                .unwrap()
                .1
                .is_none()
        );
        let old = lookup_at(&cache, &first.token, "d1", "host", "thread", "turn", now).unwrap();
        assert!(consume_at(&mut cache, &old, now));
        // A spent ticket need not wait for TTL after a proven-zero claim was
        // removed. Caller has checked durable absence before entering here.
        let (next, result) =
            issue_with_previous_at(&mut cache, f.clone(), channel, Some(previous), now, 0).unwrap();
        assert_eq!(result.as_deref(), Some(previous.as_str()));
        assert!(!consume_at(&mut cache, &old, now));
        assert_ne!(&next.read_reference, previous);
        let next_prev = &next.read_reference;
        // True monotonic expiry even with backwards wall time.
        let (_, witness) = issue_with_previous_at(
            &mut cache,
            f.clone(),
            channel,
            Some(next_prev),
            now + TTL,
            -100,
        )
        .unwrap();
        assert_eq!(witness.as_deref(), Some(next_prev.as_str()));
        assert!(lookup_at(
            &cache,
            &next.token,
            "d1",
            "host",
            "thread",
            "turn",
            now + TTL
        )
        .is_err());
        // Earlier pruned reference now cannot admit under any previous clone.
        let (_, witness) =
            issue_with_previous_at(&mut cache, f.clone(), channel, Some(previous), now + TTL, 0)
                .unwrap();
        assert_eq!(witness.as_deref(), Some(previous.as_str()));
        // The read reference remains scoped after the original cache entry
        // has disappeared. A caller cannot probe another device, host, session
        // or turn by presenting its opaque reference to a different scope.
        let mut foreign_scopes = vec![frozen("d2")];
        let mut host = f.clone();
        host.host = "new-host".into();
        foreign_scopes.push(host);
        let mut thread = f.clone();
        thread.thread = "new-thread".into();
        foreign_scopes.push(thread);
        let mut session = f.clone();
        session.session = "new-session".into();
        foreign_scopes.push(session);
        let mut turn = f.clone();
        turn.turn = "new-turn".into();
        foreign_scopes.push(turn);
        for foreign in foreign_scopes {
            assert!(
                issue_with_previous_at(&mut cache, foreign, channel, Some(previous), now + TTL, 0)
                    .unwrap()
                    .1
                    .is_none(),
                "pruned references never transfer scopes"
            );
        }
        assert!(!consume_at(&mut cache, &old, now + TTL));
        assert!(
            issue_with_previous_at(&mut cache, f, channel, Some("raw token"), now + TTL, 0)
                .unwrap()
                .1
                .is_none()
        );
    }
    #[test]
    fn stop239_damaged_guard_waits_for_every_live_ticket_on_this_device_and_session() {
        let device = "damaged-guard-private-test-device";
        let frozen = frozen(device);
        let a = issue(frozen.clone(), StopEscapeChannel::DesktopIpc).unwrap();
        let b = issue(
            FrozenStop {
                turn: "next".into(),
                ..frozen.clone()
            },
            StopEscapeChannel::DesktopIpc,
        )
        .unwrap();
        let check =
            |id: Option<&str>| check_damaged_scope(device, &frozen.host, &frozen.session, id);
        let DamagedRead::Pending(start) = check(None) else {
            panic!("live old cohort");
        };
        let clean = || check(Some(&start)) == DamagedRead::Clear;
        assert!(!clean());
        assert_eq!(
            check_damaged_scope("damaged-guard-other", &frozen.host, &frozen.session, None),
            DamagedRead::Clear
        );
        assert_eq!(
            check_damaged_scope(device, &frozen.host, "other", None),
            DamagedRead::Clear
        );
        // Tickets issued by unrelated background previews after our first recovery read
        // must not widen the original damaged marker's possible admission cohort.
        let late = issue(frozen.clone(), StopEscapeChannel::DesktopIpc).unwrap();
        expire_reference_for_test(&a.read_reference);
        assert!(!clean());
        expire_reference_for_test(&b.read_reference);
        assert!(
            clean(),
            "three GET producers must not indefinitely renew this local guard"
        );
        assert!(lookup(
            &late.token,
            device,
            &frozen.host,
            &frozen.session,
            &frozen.turn
        )
        .is_ok());
        assert!(past_reference_witness(&frozen, &a.read_reference).is_some());
        assert!(past_reference_witness(&frozen, &b.read_reference).is_none());
    }

    #[test]
    fn stop239_bounded_cache_keeps_live_confirmations() {
        let mut cache = Cache::new();
        let now = Instant::now();
        for _ in 0..MAX_PER_DEVICE {
            assert!(issue_at(
                &mut cache,
                frozen("d1"),
                StopEscapeChannel::DesktopIpc,
                now,
                0
            )
            .is_some());
        }
        assert!(issue_at(
            &mut cache,
            frozen("d1"),
            StopEscapeChannel::DesktopIpc,
            now,
            0
        )
        .is_none());
        assert_eq!(cache.len(), MAX_PER_DEVICE);
        assert!(issue_at(
            &mut cache,
            frozen("d2"),
            StopEscapeChannel::DesktopIpc,
            now,
            0
        )
        .is_some());
        assert!(issue_at(
            &mut cache,
            frozen("d1"),
            StopEscapeChannel::DesktopIpc,
            now + TTL,
            15000
        )
        .is_some());
        assert_eq!(cache.len(), 1);
    }
}
