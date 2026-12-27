//! 仅隔离构建。身份全部来自合成场景，无原窗、系统输入或外部写入能力。
use super::*;
use EffectError::*;
use Fault::*;

#[derive(Clone, Copy)]
pub(super) enum Fault {
    Occupied,
    NoTarget,
    Compose,
    Partial,
    EditBeforeSubmit,
    SwitchBeforeFill,
    SwitchBeforeSubmit,
    FillLost,
    SubmitLost,
    Conflict,
    Different,
    Replaced,
    Revoked,
    SwitchedAfterSubmit,
}

pub(crate) struct Editor {
    pub(super) live: Binding,
    pub(super) counts: (usize, usize),
    pub(super) echo_delay: usize,
    #[cfg(test)]
    pub(super) record_delay: usize,
    pub(super) consume_delay: usize,
    pub(super) fault: Option<Fault>,
    pub(super) locked: bool,
    pub(super) last_id: Option<u128>,
    pub(super) observed: bool,
}

impl Binding {
    pub(crate) fn synthetic(seed: u128) -> Self {
        Self {
            host: seed,
            terminal_birth: seed,
            process_birth: seed,
            process: seed,
            tab: seed,
            tty: seed,
            editor: seed,
            turn: seed,
            root: seed,
            workspace: seed,
            device: seed,
            pairing: seed,
            authorization: seed,
            watermark: seed,
        }
    }

    pub(crate) fn next_turn(mut self, turn: u128, watermark: u128) -> Self {
        self.turn = turn;
        self.watermark = watermark;
        self
    }
}

impl<'a> Action<'a> {
    pub(crate) fn synthetic(binding: Binding, id: u128, device_name: &'a str) -> Self {
        Self {
            binding,
            id,
            device_name,
            signature: false,
        }
    }
    pub(crate) fn with_signature(mut self, enabled: bool) -> Self {
        self.signature = enabled;
        self
    }
    pub(crate) fn matches(&self, binding: Binding, id: u128) -> bool {
        self.binding == binding && self.id == id
    }
}

impl Editor {
    pub(crate) fn new(live: Binding) -> Self {
        Self {
            live,
            counts: (0, 0),
            echo_delay: 0,
            #[cfg(test)]
            record_delay: 0,
            consume_delay: 0,
            fault: None,
            locked: false,
            last_id: None,
            observed: false,
        }
    }

    pub(crate) fn counts(&self) -> (usize, usize) {
        self.counts
    }

    // 只有外层已核销且新回合、水位均已推进，才由合成场景更新同一编辑器。
    pub(crate) fn advance(&mut self, next: Binding) -> bool {
        if !self.observed
            || self.live.next_turn(next.turn, next.watermark) != next
            || next.turn == 0
            || self.live.turn == next.turn
            || self.live.watermark >= next.watermark
            || self.counts.0 != self.counts.1
        {
            return false;
        }
        self.live = next;
        self.locked = false;
        self.observed = false;
        true
    }

    pub(crate) fn execute(
        &mut self,
        action: Action<'_>,
        body: &str,
        read: impl FnMut(&Action<'_>, &str) -> Record,
    ) -> Outcome {
        // 当前编辑器只保留最近一次执行权。跨重启、跨设备与历史 ID 仍由主链持久排他。
        if self.last_id == Some(action.id) {
            return Outcome::AlreadyClaimed;
        }
        let mut port = Interaction {
            editor: self,
            draft: String::new(),
        };
        let result = run(&mut port, action, body, read);
        if result == Outcome::Observed {
            self.observed = true;
        }
        result
    }
}

// 稿件只在本次比对期间驻留，不进 Editor、日志或回执。未知时保留占位，不提供清稿接口。
struct Interaction<'a> {
    editor: &'a mut Editor,
    draft: String,
}
impl Interaction<'_> {
    fn same(&self, action: &Action<'_>) -> Result<(), Blocked> {
        if action.binding != self.editor.live
            || action.id == 0
            || self.editor.live.host == 0
            || self.editor.live.turn == 0
            || self.editor.live.watermark == 0
        {
            return Err(Blocked::Changed);
        }
        Ok(())
    }
}
impl Port for Interaction<'_> {
    fn recheck_empty(&self, action: &Action<'_>) -> Result<(), Blocked> {
        self.same(action)?;
        if self.editor.locked {
            return Err(Blocked::Conflict);
        }
        match self.editor.fault {
            Some(Occupied) => Err(Blocked::Occupied),
            Some(NoTarget) => Err(Blocked::Unavailable),
            Some(Compose) => Err(Blocked::Unknown),
            _ => Ok(()),
        }
    }

    fn fill_if_empty(&mut self, action: &Action<'_>, text: &str) -> Result<(), EffectError> {
        if matches!(self.editor.fault, Some(SwitchBeforeFill)) {
            self.editor.live.tab ^= 1;
        }
        self.recheck_empty(action).map_err(Rejected)?;
        self.editor.locked = true;
        self.editor.last_id = Some(action.id);
        self.editor.counts.0 += 1;
        self.draft.push_str(text);
        match self.editor.fault {
            Some(Partial) => {
                self.draft.pop();
            }
            Some(FillLost) => return Err(Uncertain(Blocked::Timeout)),
            _ => {}
        }
        Ok(())
    }

    fn poll(&mut self, action: &Action<'_>, text: &str, phase: &Phase) -> Result<bool, Blocked> {
        self.same(action)?;
        let delay = match phase {
            Phase::Echo => &mut self.editor.echo_delay,
            Phase::Consumed => &mut self.editor.consume_delay,
        };
        if *delay > 0 {
            *delay -= 1;
            return Ok(false);
        }
        match phase {
            Phase::Echo if self.draft == text => Ok(true),
            Phase::Consumed if self.draft.is_empty() => Ok(true),
            _ => Err(Blocked::Mismatch),
        }
    }

    fn submit_if_exact(&mut self, action: &Action<'_>, text: &str) -> Result<(), EffectError> {
        match self.editor.fault {
            Some(SwitchBeforeSubmit) => self.editor.live.tab ^= 1,
            Some(EditBeforeSubmit) => self.draft.push(' '),
            Some(Revoked) => return Err(Rejected(Blocked::Denied)),
            _ => {}
        }
        self.same(action).map_err(Rejected)?;
        if self.draft != text {
            return Err(Rejected(Blocked::Mismatch));
        }
        self.editor.counts.1 += 1;
        // 模拟提交消费完整稿件，停止后没有任何恢复执行入口。
        drop(std::mem::take(&mut self.draft));
        match self.editor.fault {
            Some(SwitchedAfterSubmit) => self.editor.live.tab ^= 1,
            Some(SubmitLost) => return Err(Uncertain(Blocked::Timeout)),
            _ => {}
        }
        Ok(())
    }
}
