//! 单次回收决策。等待和终止操作由本次持有的原始句柄执行。
use std::{io, time::Duration};

pub(super) fn may_stop(born: Option<u64>, current: Option<u64>, verified: bool) -> bool {
    verified && born.is_some() && born == current
}

#[derive(Default)]
pub(super) struct Stop {
    attempted: bool,
    pub(super) killed: bool,
}

impl Stop {
    pub(super) fn step(
        &mut self,
        live: io::Result<bool>,
        elapsed: Duration,
        kill: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if self.attempted || elapsed >= Duration::from_secs(30) || !live? {
            return Ok(());
        }
        // 失败也消费本次停止机会，迟到的结果只靠原句柄观察。
        self.attempted = true;
        kill()?;
        self.killed = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agy_r6_t13_02_unverified_image_never_stops() {
        for (expected, current, verified, allowed) in [
            (Some(1), Some(1), true, true),
            (Some(1), Some(2), true, false),
            (None, None, true, false),
            (Some(1), Some(1), false, false),
        ] {
            let mut stop = Stop::default();
            if may_stop(expected, current, verified) {
                stop.step(Ok(true), Duration::from_secs(1), || Ok(()))
                    .unwrap();
            }
            assert_eq!(stop.killed, allowed, "verified={verified}");
        }
    }
    #[test]
    fn agy_r6_t13_03_platform_reap_slow_exit() {
        for accepted in [true, false] {
            let mut calls = 0;
            let mut stop = Stop::default();
            for elapsed in [4, 6, 24, 30, 120] {
                let _ = stop.step(Ok(true), Duration::from_secs(elapsed), || {
                    calls += 1;
                    if accepted {
                        Ok(())
                    } else {
                        Err(io::ErrorKind::PermissionDenied.into())
                    }
                });
            }
            assert_eq!(calls, 1);
            assert_eq!(stop.killed, accepted);
        }
    }
    #[test]
    fn agy_r6_t13_02_lost_owner() {
        let mut stop = Stop::default();
        let mut calls = 0;
        for (live, elapsed) in [
            (Err(io::ErrorKind::BrokenPipe.into()), 1),
            (Ok(false), 2),
            (Ok(true), 30),
        ] {
            let _ = stop.step(live, Duration::from_secs(elapsed), || {
                calls += 1;
                Ok(())
            });
        }
        assert_eq!(calls, 0);
        assert!(!stop.killed);
    }
}
