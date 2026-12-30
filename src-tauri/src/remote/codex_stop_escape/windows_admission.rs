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
    let dto = StopTarget {
        host_id: frozen.host.clone(),
        session_id: frozen.session.clone(),
        turn_id: frozen.turn.clone(),
        channel,
        generation_digest,
        token: token.clone(),
        expires_at_ms: unix_ms.checked_add(TTL.as_millis() as i64)?,
    };
    cache.insert(
        token.clone(),
        Ticket {
            frozen,
            channel,
            expires: now.checked_add(TTL)?,
            token,
            spent: None,
        },
    );
    Some(dto)
}

pub(crate) fn issue(frozen: FrozenStop, channel: StopEscapeChannel) -> Option<StopTarget> {
    let unix_ms = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    let mut cache = cache().lock().ok()?;
    issue_at(&mut cache, frozen, channel, Instant::now(), unix_ms)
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
