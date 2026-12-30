// 只有实际 worker 的这次同步查询可见标记。其他调用方无法贡献计数。
use std::sync::Mutex;
tokio::task_local! {pub(super) static WORKER:(u64,u64);}
static ACTIVE: Mutex<Option<Watch>> = Mutex::new(None);

struct Watch {
    generation: (u64, u64),
    action: String,
    scope: String,
    count: usize,
}
impl Watch {
    fn record(&mut self, action: &str, scope: &str) {
        if self.action == action
            && self.scope == scope
            && WORKER.try_with(|g| *g == self.generation).unwrap_or(false)
        {
            self.count += 1;
        }
    }
}
pub(crate) struct Probe(());
impl Probe {
    pub(crate) fn start(listener: u64, epoch: u64, action: &str, scope: String) -> Self {
        let mut active = ACTIVE.lock().unwrap();
        assert!(active.is_none());
        *active = Some(Watch {
            generation: (listener, epoch),
            action: action.into(),
            scope,
            count: 0,
        });
        Self(())
    }
    pub(crate) fn count(&self) -> usize {
        ACTIVE.lock().unwrap().as_ref().unwrap().count
    }
}
impl Drop for Probe {
    fn drop(&mut self) {
        *ACTIVE.lock().unwrap() = None;
    }
}
pub(super) fn skipped(action: &str, scope: &str) {
    // 在数据库查询内不等待观察者，不把测试锁引入生产锁序。
    if let Ok(mut slot) = ACTIVE.try_lock() {
        if let Some(w) = slot.as_mut() {
            w.record(action, scope);
        }
    }
}
#[test]
fn r3_product_evidence_skip_identity() {
    let mut w = Watch {
        generation: (2, 3),
        action: "a".into(),
        scope: "x".into(),
        count: 0,
    };
    w.record("a", "x");
    for (g, a, s) in [
        ((1, 3), "a", "x"),
        ((2, 1), "a", "x"),
        ((2, 3), "b", "x"),
        ((2, 3), "a", "y"),
    ] {
        WORKER.sync_scope(g, || w.record(a, s));
    }
    assert_eq!(w.count, 0);
    for n in 1..=2 {
        WORKER.sync_scope((2, 3), || w.record("a", "x"));
        assert_eq!(w.count, n);
    }
}
