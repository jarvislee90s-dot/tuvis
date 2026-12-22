//! 事件只唤醒。以下证据必须来自原生同代回合，不能从监测颜色或时间戳生成。
use crate::session::TurnTermination;

pub(crate) fn can_relay(
    term: TurnTermination,
    matched: bool,
    idle: bool,
    paused: bool,
    unsettled: bool,
) -> bool {
    term == TurnTermination::Completed && matched && idle && !paused && !unsettled
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Progress {
    pub source: Option<(super::peer::ProcessKey, String, [u8; 32])>,
    pub turn: String,
    pub order: u64,
    pub term: TurnTermination,
    pub owner: Option<String>,
    pub pending: bool,
    pub running_child: bool,
    pub disconnected: bool,
}

impl Progress {
    pub(crate) fn source_for(
        t: &super::evidence::Target,
    ) -> (super::peer::ProcessKey, String, [u8; 32]) {
        (t.peer.service.clone(), t.peer.root.clone(), t.workspace)
    }
}
