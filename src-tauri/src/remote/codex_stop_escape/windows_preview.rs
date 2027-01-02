//! 同一宿主启动代际/设备/会话的短时只读预览；不缓存确认票、writer、原始 proof 或句柄。
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

struct Flight<V> {
    deadline: Instant,
    result: OnceCell<(Instant, V)>,
}
pub(crate) struct PreviewFlights<V> {
    entries: Mutex<HashMap<[String; 4], Arc<Flight<V>>>>,
}
impl<V: Clone> PreviewFlights<V> {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }
    pub(crate) async fn read(
        &self,
        key: [String; 4],
        deadline: Instant,
        init: impl Future<Output = V>,
    ) -> Option<V> {
        let entry = {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let mut entries = self.entries.try_lock().ok()?;
            entries.retain(|_, e| {
                e.deadline > now
                    && e.result
                        .get()
                        .is_none_or(|(at, _)| now.duration_since(*at) < Duration::from_millis(100))
            });
            if entries.len() >= 8 && !entries.contains_key(&key) {
                return None;
            }
            Arc::clone(entries.entry(key).or_insert_with(|| {
                Arc::new(Flight {
                    deadline,
                    result: OnceCell::new(),
                })
            }))
        };
        let cutoff = entry.deadline.min(deadline);
        let (_, v) = tokio::time::timeout_at(
            cutoff.into(),
            entry.result.get_or_init(|| async {
                let v = init.await;
                (Instant::now(), v)
            }),
        )
        .await
        .ok()?;
        (Instant::now() < cutoff).then(|| v.clone())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    #[tokio::test]
    async fn three_reads_share_only_one_scope_and_expire() {
        let calls = AtomicUsize::new(0);
        let flights = PreviewFlights::new();
        let run = |device: &str| {
            let key = [
                "boot".into(),
                device.to_owned(),
                "session".into(),
                "41".into(),
            ];
            flights.read(key, Instant::now() + Duration::from_millis(750), async {
                tokio::task::yield_now().await;
                calls.fetch_add(1, Ordering::SeqCst)
            })
        };
        let (a, b, c) = tokio::join!(run("a"), run("a"), run("a"));
        assert_eq!((a, b, c), (Some(0), Some(0), Some(0)));
        assert_eq!(run("b").await, Some(1));
        assert_eq!(run("a").await, Some(0));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(run("a").await, Some(2));
    }
}
