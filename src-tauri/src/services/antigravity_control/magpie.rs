//! 按 1.6.4 只读样本识别未裁剪行结构。任何屏面都不能证明编辑器可定向或确实为空。
#![cfg_attr(not(test), allow(dead_code))]

pub(crate) enum Sample<'a> {
    Frame(&'a [&'a str]),
    Timeout,
    Cold,
    Denied,
    Unavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Observation {
    Occupied,
    EmptyCandidate,
    Unknown,
    Timeout,
    Cold,
    Denied,
    Unavailable,
}

pub(crate) fn classify(sample: Sample<'_>) -> Observation {
    use Observation::*;
    let rows = match sample {
        Sample::Frame(rows) => rows,
        Sample::Timeout => return Timeout,
        Sample::Cold => return Cold,
        Sample::Denied => return Denied,
        Sample::Unavailable => return Unavailable,
    };
    // 限制瞬时处理量。只跳过真正的空行，不在编辑行上 trim。
    if rows.len() > 512 || rows.iter().any(|r| r.len() > 8192) {
        return Unknown;
    }
    let Some(last) = rows.iter().rposition(|r| !r.is_empty()) else {
        return Unknown;
    };
    let [history @ .., top, prompt, bottom, status] = &rows[..=last] else {
        return Unknown;
    };
    let is_border = |row: &str| row.len() >= 3 * '─'.len_utf8() && row.chars().all(|c| c == '─');
    const SHORTCUTS: &str = "? for shortcuts ";
    let footer = |row: &str| {
        let status = row.strip_prefix(SHORTCUTS).unwrap_or(row);
        status
            .trim_start_matches(' ')
            .strip_prefix("magpie/")
            .is_some_and(|suffix| {
                !suffix.is_empty() && !suffix.chars().any(|c| c.is_whitespace() || c.is_control())
            })
    };
    if !history
        .iter()
        .any(|row| row.trim_start_matches(' ') == "Antigravity CLI 1.6.4")
        || !is_border(top)
        || top != bottom
        || !footer(status)
        || history
            .windows(4)
            .any(|w| is_border(w[0]) && w[1].starts_with('>') && w[2] == w[0] && footer(w[3]))
    {
        return Unknown;
    }
    match *prompt {
        // 纯空格稿被裁剪后也只剩提示符，未保留快捷提示的帧不能作为空稿候选。
        ">" if status.starts_with(SHORTCUTS) => EmptyCandidate,
        line if line.starts_with("> ")
            && !line[2..].trim().is_empty()
            && !line.chars().any(char::is_control) =>
        {
            Occupied
        }
        _ => Unknown,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    Occupied,
    Unknown,
    Timeout,
    Cold,
    Denied,
    Unavailable,
    Changed,
    InvalidText,
    Mismatch,
    Conflict,
}

impl Observation {
    pub(crate) fn block(self) -> Blocked {
        match self {
            Self::Occupied => Blocked::Occupied,
            Self::Unknown => Blocked::Unknown,
            Self::Timeout => Blocked::Timeout,
            Self::Cold => Blocked::Cold,
            Self::Denied => Blocked::Denied,
            Self::EmptyCandidate | Self::Unavailable => Blocked::Unavailable,
        }
    }
}

#[cfg(test)]
#[path = "magpie/tests.rs"]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    // 此调用没有新执行资格。只查原动作，不能写回未发或解除同根占位。
    AlreadyClaimed,
    NotSent(Blocked),
    DraftPossible(Blocked),
    SubmissionPossible(Blocked),
    Observed,
}

#[cfg(any(test, all(debug_assertions, feature = "agy-r6-harness")))]
#[path = "magpie/synthetic.rs"]
pub(crate) mod synthetic;

// 只表示本机受信采集器给出的不透明代际。没有 serde，也没有从请求/屏面生成身份的入口。
// 本轮唯一构造点在隔离替身。正式记录水位和物理对象由主链核实，不能用路径或秒级时间代替。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Binding {
    host: u128,
    terminal_birth: u128,
    process_birth: u128,
    process: u128,
    tab: u128,
    tty: u128,
    editor: u128,
    turn: u128,
    root: u128,
    workspace: u128,
    device: u128,
    pairing: u128,
    authorization: u128,
    watermark: u128,
}

// 一次登记的执行权，不能复制。持久化排他、重放和恢复均由主链负责。
pub(crate) struct Action<'a> {
    binding: Binding,
    id: u128,
    device_name: &'a str,
    signature: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Record {
    Pending,
    UniqueMatch,
    Mismatch,
    Conflict,
    Replaced,
}

enum EffectError {
    Rejected(Blocked),
    Uncertain(Blocked),
}

enum Phase {
    Echo,
    Consumed,
}

// 端口私有。正式适配器必须能在消费动作当下原子地同时验证身份、授权、回合、稿件与定向。
// 普通屏读、全局前台、进程级事件均不能实现这个契约。
trait Port {
    fn recheck_empty(&self, action: &Action<'_>) -> Result<(), Blocked>;
    fn fill_if_empty(&mut self, action: &Action<'_>, text: &str) -> Result<(), EffectError>;
    fn poll(&mut self, action: &Action<'_>, text: &str, phase: &Phase) -> Result<bool, Blocked>;
    fn submit_if_exact(&mut self, action: &Action<'_>, text: &str) -> Result<(), EffectError>;
}

// 合成端每步最多推进 8 帧，无睡眠或无界循环。真实端还须有单次调用与总墙钟预算。
fn until(mut check: impl FnMut() -> Result<bool, Blocked>) -> Result<(), Blocked> {
    for _ in 0..8 {
        if check()? {
            return Ok(());
        }
    }
    Err(Blocked::Timeout)
}

fn safe_text(text: &str, limit: usize) -> bool {
    !text.is_empty()
        && text.len() <= limit
        && text.trim() == text
        && text.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '一'..='鿿' | ' ' | '.' | ',' | '?' | '。' | '，' | '？')
        })
}

fn run(
    port: &mut impl Port,
    action: Action<'_>,
    body: &str,
    mut read: impl FnMut(&Action<'_>, &str) -> Record,
) -> Outcome {
    use Outcome::*;
    if !safe_text(body, 64) || (action.signature && !safe_text(action.device_name, 24)) {
        return NotSent(Blocked::InvalidText);
    }
    let text = crate::inject::normalize::compose_injection_flagged(
        action.device_name,
        body,
        action.signature,
    );
    if let Err(reason) = port.recheck_empty(&action) {
        return NotSent(reason);
    }
    // 消费时再次核对。仅原子守卫明确拒绝时能证明零写。
    if let Err(error) = port.fill_if_empty(&action, &text) {
        return match error {
            EffectError::Rejected(reason) => NotSent(reason),
            EffectError::Uncertain(reason) => DraftPossible(reason),
        };
    }
    if let Err(reason) = until(|| port.poll(&action, &text, &Phase::Echo)) {
        return DraftPossible(reason);
    }
    if let Err(error) = port.submit_if_exact(&action, &text) {
        return match error {
            EffectError::Rejected(reason) => DraftPossible(reason),
            EffectError::Uncertain(reason) => SubmissionPossible(reason),
        };
    }
    if let Err(reason) = until(|| port.poll(&action, &text, &Phase::Consumed)) {
        return SubmissionPossible(reason);
    }
    // 同窗已消费仍不是正式回执。正式核对由主链按原动作、本次水位及最终载荷提供。
    match until(|| match read(&action, &text) {
        Record::Pending => Ok(false),
        Record::UniqueMatch => Ok(true),
        Record::Mismatch => Err(Blocked::Mismatch),
        Record::Conflict => Err(Blocked::Conflict),
        Record::Replaced => Err(Blocked::Changed),
    }) {
        Ok(()) => Observed,
        Err(reason) => SubmissionPossible(reason),
    }
}
