//! 停止与中断后插队按同一个原生回合排他，窗口和设备不参与对象键。
use super::{evidence::Target, queue::Progress};
use crate::session::TurnTermination;

pub(crate) fn can_stop(requested: &str, current: Option<&str>, running: bool) -> bool {
    running && !requested.trim().is_empty() && current == Some(requested)
}
pub(crate) fn running(t: &Target, p: &Progress, busy: bool, child: bool) -> bool {
    can_stop(&t.turn, Some(&p.turn), busy)
        && !child
        && !p.pending
        && !p.running_child
        && !p.disconnected
        && p.term == TurnTermination::Unknown
        && p.order == t.order
        && p.source.as_ref() == Some(&Progress::source_for(t))
}
pub(crate) fn object_key(turn: &str) -> String {
    crate::database::dao::antigravity_control::digest("interrupt-turn", &[turn])
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Jump {
    Native,
    AfterStop,
    Block,
}
pub(crate) fn jump(queued: bool, native: bool, confirmed_stop: bool, uncertain: bool) -> Jump {
    if !queued || uncertain {
        Jump::Block
    } else if native {
        Jump::Native
    } else if confirmed_stop {
        Jump::AfterStop
    } else {
        Jump::Block
    }
}
#[test]
fn agy_p4_t28_one_selected() {
    assert_eq!(jump(true, true, false, false), Jump::Native);
    assert_eq!(jump(true, false, true, false), Jump::AfterStop);
    assert_eq!(jump(true, false, true, true), Jump::Block);
    assert_eq!(jump(false, true, true, false), Jump::Block);
}
