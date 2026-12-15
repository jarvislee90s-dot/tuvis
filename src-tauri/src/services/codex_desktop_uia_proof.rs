//! Windows 原线程身份判据（纯函数，零 I/O、零副作用）。
//!
//! # 为什么需要独立的一层
//!
//! Windows 版 Codex Desktop 的主内容区**不暴露任何稳定线程 ID**：2026-11-29 实测
//! 窗口内 549 个 UIA 节点中 GUID 命中 **0**（`AutomationId`/`Name`/`HelpText` 全查）。
//! 因此「当前窗口加载的是哪条线程」不能由窗口自报，只能由**窗口之外的独立证据**推出。
//!
//! 本模块提供两个纯函数，对应两个**不同时机**：
//!
//! | 函数 | 时机 | 作用 |
//! | --- | --- | --- |
//! | [`preflight_target`] | **任何深链之前** | 只用索引与 rollout 判断"值不值得跳" |
//! | [`prove_target`] | **填入/提交之前** | 再加上窗口样本，判断"此刻是否就在目标上" |
//!
//! 分成两个函数是刻意的：窗口停在 A 而请求 B 时，目标的 `prove_target` 可能拒绝；
//! 这个拒绝不能证明当前视图属于批准范围。导航前还必须用同一帧正向核证获准
//! 旁路线，只有该旁路线通过预检与现场核证才可进入单次导航。
//!
//! 两者都不导航、不填入、不提交、不写库、不读文件、不构造请求。
//!
//! # 放行条件（两个函数都成立才算）
//!
//! **预检（深链前）**：
//! 1. 请求字段完整且非空白；
//! 2. 索引遍历**完整**（未截断、未失败、未预裁剪）；
//! 3. 与期望标题同名的记录**恰好 1 条**（**归档项也计入歧义**——无法证明官方窗口
//!    当前不可能加载它），且**不存在任何同名但读不出的历史**；
//! 4. 该记录未归档、`threads.id` 与请求一致、`cwd` 与请求一致；
//! 5. rollout **完整读到底**，`session_meta.id` 存在且等于请求 ID。
//!
//! **现场核证（填入/提交前）**：
//! 6. 宿主三元组与**窗口实例代际**都与批准时逐项相同；
//! 7. 侧栏枚举自洽（**不要求选中态**——Windows UIA 不暴露它，见 [`ObservedRow`]）；
//! 8. 内容区样本与侧栏来自**同一次**采样，序号非零；若本动作发生过导航，
//!    序号必须**严格大于**导航完成时的序号（旧帧不能充当跳转后的新证据）；
//! 9. 内容区消息序列**完整等于** rollout 尾部、该段唯一，且至少两组完整问答
//!    （每条消息的正文必须非空白——空正文无法证明"读到了完整消息"）。
//!
//! # 明确不作身份的东西
//!
//! 窗口标题、焦点、`RuntimeId`、路径 basename、深链调用返回码——一律不得当作稳定
//! 线程 ID。`BindingSource` 只有一个变体，就是为了让"从标题倒推身份"这类实现
//! 无法通过类型检查表达出来。
//!
//! # 内容样本的处置
//!
//! 契约上只搬运摘要（[`NonBlankDigest`]），正文不进本模块。`NonBlankDigest` 只能由
//! **非空白正文**构造，因此"读不到正文"与"正文是空字符串"都无法伪装成有效消息。

/// 消息摘要：`sha256_prefix12` 的 12 位小写 hex。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MessageDigest([u8; 12]);

impl MessageDigest {
    /// 摘要的固定长度（hex 字符数）。
    pub const LEN: usize = 12;

    /// 从 12 位小写 hex 构造。长度不对、含非 hex 字符一律 `None`。
    pub fn parse(s: &str) -> Option<Self> {
        let bytes = s.as_bytes();
        if bytes.len() != Self::LEN {
            return None;
        }
        let mut out = [0u8; Self::LEN];
        for (i, b) in bytes.iter().enumerate() {
            out[i] = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                _ => return None,
            };
        }
        Some(Self(out))
    }

    /// 从正文算摘要。**调用方算完必须丢弃正文**，本模块不持有正文。
    pub fn of_text(text: &str) -> Self {
        let hex = crate::services::codex_desktop_window::sha256_prefix12(text);
        Self::parse(&hex).unwrap_or(Self([0u8; Self::LEN]))
    }

    /// hex 表示（用于 wire / 测试比对，不含正文）。
    pub fn as_hex(self) -> String {
        self.0.iter().map(|b| format!("{b:x}")).collect::<String>()
    }
}

/// 自定义 `Debug`：只打摘要本身，不打任何可能被误塞进来的正文。
impl std::fmt::Debug for MessageDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MessageDigest({})", self.as_hex())
    }
}

/// **非空白正文**的摘要。
///
/// 类型层面保证"这条消息确实读到了内容"：
///
/// * [`MessageDigest::of_text`] 对空串也返回一个合法摘要，于是两侧都传空正文时
///   `[User(空), Assistant(空), User(空), Assistant(空)]` 能"对上"并凑出两组问答
///   （复审 2026-11-29 Critical-3）。
/// * 本类型只能由 [`NonBlankDigest::of_text`] 构造，而它对空白正文返回 `None`。
///
/// 因此"读不到正文"必须由调用方显式处理（跳过该条或整体拒），不能折成空正文摘要
/// 混进对位。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct NonBlankDigest(MessageDigest, DigestKind);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum DigestKind {
    Text,
    MissingTitle,
    Boundary,
    Uncertain,
}

impl NonBlankDigest {
    /// 从**非空白**正文构造。空白（含全空格/换行）一律 `None`。
    pub fn of_text(text: &str) -> Option<Self> {
        if text.trim().is_empty() {
            return None;
        }
        Some(Self(MessageDigest::of_text(text), DigestKind::Text))
    }

    /// 写准入的 UIA 文本。没有结构证据时，末尾疑似时钟/用时可能是原文，拒绝。
    pub fn of_visible_text(text: &str) -> Option<Self> {
        if strip_uia_message_chrome(text) != text.trim_end() {
            return None;
        }
        Self::of_rendered_message(text)
    }

    fn of_rendered_message(text: &str) -> Option<Self> {
        if !visible_projection_is_known(text) {
            return None;
        }
        Self::of_text(&normalize_visible_text(text))
    }

    pub(crate) fn missing_title() -> Self {
        Self(
            MessageDigest([0; MessageDigest::LEN]),
            DigestKind::MissingTitle,
        )
    }

    /// 从 **UIA 渲染文本**构造（仅供诊断）：先剔除消息气泡外的界面元数据（相对时间、
    /// “用时 …”状态、“最新一条回复”定位标签），再按可见正文归一化。
    ///
    /// 与 [`NonBlankDigest::of_visible_text`] 的差别只在 UIA 侧：正式历史不含
    /// 这些气泡装饰，若把它们算进摘要，尾部对位永远不可能相等。
    pub fn of_uia_visible_text(text: &str) -> Option<Self> {
        let normalized = normalize_uia_visible_text(text);
        if normalized.is_empty() {
            return None;
        }
        Some(Self(MessageDigest::of_text(&normalized), DigestKind::Text))
    }

    /// 底层摘要（用于 wire）。
    pub fn digest(self) -> MessageDigest {
        self.0
    }

    /// hex 表示。
    pub fn as_hex(self) -> String {
        self.0.as_hex()
    }

    /// **仅回放/诊断用**：从已脱敏样本里的 12 位摘要 hex 还原可见正文指纹。
    ///
    /// 生产路径必须由正文经 [`Self::of_uia_visible_text`] 计算；该构造器存在的
    /// 唯一目的是让结构观测样本可离线回放，不接触任何真实正文。
    pub fn from_visible_hex(hex: &str) -> Option<Self> {
        MessageDigest::parse(hex).map(|digest| Self(digest, DigestKind::Text))
    }

    /// **仅测试用**：直接包一个已知摘要，用于构造"对不上"的夹具。
    ///
    /// 生产路径不应使用——它绕过了"正文非空白"这一保证。
    #[cfg(test)]
    pub fn from_digest_for_test(d: MessageDigest) -> Self {
        Self(d, DigestKind::Text)
    }
}

impl std::fmt::Debug for NonBlankDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NonBlankDigest({})", self.as_hex())
    }
}

/// 剔除 UIA 消息气泡尾部的界面元数据。
///
/// Windows 版把发送时间、回答用时与“最新一条回复”定位标签拼进同一条 Text
/// 节点；正式历史里没有这些装饰。只认**行尾**的固定形态，正文中间的相同时段
/// 文本不受影响。形态来自 2026-12-01 实机 dump：
///
/// * `…正文16:20`
/// * `…正文16:21用时 2分钟 5秒`
/// * `…正文7:35最新一条回复`
/// * `…正文8:49最新一条回复请求批准`
fn strip_uia_message_chrome(text: &str) -> String {
    let mut value = text.trim_end().to_string();
    for _ in 0..8 {
        let before = value.clone();
        value = value.trim_end().to_string();
        if let Some(stripped) = value.strip_suffix("请求批准") {
            value = stripped.to_string();
            continue;
        }
        if let Some(stripped) = value.strip_suffix("最新一条回复") {
            value = stripped.to_string();
            continue;
        }
        if let Some(stripped) = strip_trailing_duration(&value) {
            value = stripped;
            continue;
        }
        if let Some(stripped) = strip_trailing_clock(&value) {
            value = stripped;
            continue;
        }
        if value == before {
            break;
        }
    }
    value.trim_end().to_string()
}

/// `用时 2分钟 5秒` / `用时 1秒`（允许任意空白）。
fn strip_trailing_duration(text: &str) -> Option<String> {
    let start = text.rfind("用时")?;
    let candidate = &text[start..];
    if !candidate.ends_with('秒') || !candidate.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let allowed = candidate.chars().all(|c| {
        c.is_ascii_digit() || c.is_whitespace() || matches!(c, '用' | '时' | '分' | '钟' | '秒')
    });
    if !allowed {
        return None;
    }
    Some(text[..start].to_string())
}

/// 行尾 `H:MM` / `HH:MM`（前面不能紧跟数字，避免误删正文里的更长数字串）。
fn strip_trailing_clock(text: &str) -> Option<String> {
    let start = text
        .char_indices()
        .rev()
        .find(|(_, c)| !c.is_ascii_digit() && *c != ':')
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    let candidate = &text[start..];
    let (hour, minute) = candidate.split_once(':')?;
    if minute.len() != 2
        || hour.is_empty()
        || hour.len() > 2
        || !hour.chars().all(|c| c.is_ascii_digit())
        || !minute.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(text[..start].to_string())
}

/// UIA 专用可见正文归一化：剔除气泡装饰后走同一套 Markdown/空白归一化。
pub fn normalize_uia_visible_text(text: &str) -> String {
    normalize_visible_text(&strip_uia_message_chrome(text))
}

/// Markdown 表格分隔行（例如 `|---:|---|`）在 UIA 渲染里不存在，整行丢弃。
fn is_table_separator_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|')
        && trimmed.ends_with('|')
        && trimmed.contains('-')
        && trimmed
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

/// 只接受无歧义的行内链接标签。可识别纯文本和少量完整包裹的行内强调；
/// 嵌套链接、图片、引用式链接、代码上下文、转义及部分行内标记留作不确定证据。
fn simple_link_label(mut label: &str) -> Option<&str> {
    let mut wrapped = false;
    let mut previous = None;
    for _ in 0..3 {
        let Some(delimiter) = ["***", "___", "**", "__", "~~", "*", "_"]
            .into_iter()
            .find(|delimiter| label.starts_with(*delimiter))
        else {
            break;
        };
        let marker = delimiter.as_bytes()[0];
        if previous == Some(marker) {
            return None;
        }
        label = label.strip_prefix(delimiter)?.strip_suffix(delimiter)?;
        if label.is_empty() || label.trim() != label {
            return None;
        }
        previous = Some(marker);
        wrapped = true;
    }
    if label.trim().is_empty()
        || label.trim_start().starts_with(['#', '>', '-', '+'])
        || label.chars().any(|ch| {
            matches!(
                ch,
                '*' | '_' | '`' | '~' | '[' | ']' | '\\' | '<' | '>' | '&' | '|' | '\r' | '\n'
            )
        })
        || (wrapped
            && (!label.starts_with(char::is_alphanumeric)
                || !label.ends_with(char::is_alphanumeric)))
    {
        return None;
    }
    Some(label)
}

/// 不用尚未与 UIA 对位验证的块级 Markdown 去证明正文不相等。
fn has_unverified_markdown_blocks(text: &str) -> bool {
    text.lines().any(|line| {
        is_unverified_markdown_block_line(line)
            || line.strip_prefix("- ").is_some_and(|item| {
                item.starts_with("- ") || is_unverified_markdown_block_line(item)
            })
    })
}

fn is_unverified_markdown_block_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let first = trimmed.as_bytes()[0];
    // Setext 下划线也可以只有一个 = 或 -。主题分隔线还允许分隔空格。
    let underline = matches!(first, b'=' | b'-') && trimmed.bytes().all(|ch| ch == first);
    let ruler = matches!(first, b'-' | b'*' | b'_')
        && trimmed
            .bytes()
            .filter(|ch| !ch.is_ascii_whitespace())
            .all(|ch| ch == first)
        && trimmed.bytes().filter(|&ch| ch == first).count() >= 3;
    let heading_len = trimmed.bytes().take_while(|&ch| ch == b'#').count();
    let atx = (1..=6).contains(&heading_len)
        && trimmed
            .as_bytes()
            .get(heading_len)
            .is_none_or(u8::is_ascii_whitespace);
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    let ordered = (1..=9).contains(&digits)
        && matches!(
            trimmed.as_bytes().get(digits..),
            Some([b'.' | b')', whitespace, ..]) if whitespace.is_ascii_whitespace()
        );
    atx || underline
        || ruler
        || ordered
        || trimmed.starts_with('>')
        || trimmed.starts_with("~~~")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("+ ")
        || line.starts_with("    ")
        || line.starts_with(char::from(9))
        || (line.len() != line.trim_start().len() && trimmed.starts_with("- "))
        || is_table_separator_line(line)
}

fn visible_projection_is_known(text: &str) -> bool {
    // 独立于是否包含链接。转义、实体（含多层编码）、原生 HTML/自动链接和
    // 代码上下文不在本判据的已验证子集；不对其作确定的可见投影。
    if text.contains(['`', '\\'])
        || has_unverified_markdown_blocks(text)
        || text.as_bytes().windows(2).any(|pair| match pair {
            [b'&', next] => next.is_ascii_alphanumeric() || *next == b'#',
            [b'<', next] => next.is_ascii_alphanumeric() || matches!(*next, b'/' | b'!' | b'?'),
            _ => false,
        })
    {
        return false;
    }
    if !text.contains('[') {
        return true;
    }
    let mut offset = 0;
    while let Some(relative) = text[offset..].find('[') {
        let open = offset + relative;
        let before = &text[..open];
        let current_line = before.rsplit('\n').next().unwrap_or_default();
        if before.ends_with('!')
            || current_line.starts_with("    ")
            || current_line.starts_with('\t')
        {
            return false;
        }
        let Some((label, destination)) = text[open + 1..].split_once("](") else {
            return false;
        };
        let Some((url, after)) = destination.split_once(')') else {
            return false;
        };
        if simple_link_label(label).is_none()
            || url.is_empty()
            || url.chars().any(|ch| {
                ch.is_whitespace() || matches!(ch, '(' | '[' | ']' | '<' | '>' | '"' | '\'')
            })
            || after.starts_with(')')
            || after.trim_start().len() < after.len()
                && !after.trim_start().is_empty()
                && after[..after.len() - after.trim_start().len()].contains(['\r', '\n'])
        {
            return false;
        }
        offset = text.len() - after.len();
    }
    true
}

/// 这些字符在普通正文与已确认的行内链接标签中都走同一规则。
fn drops_inline_character(ch: char) -> bool {
    matches!(ch, '*' | '_' | '`' | '~' | '•' | '·')
}

/// 把 UIA 渲染文本与 rollout Markdown 源归一到同一“可见文本”形态。
///
/// 只做保守处理：Markdown 链接保留标签、丢弃 URL；去掉强调/代码/表格标记、
/// 行首标题/引用/列表符号、HTML 标签；空白全部折叠。控件标签由 UIA 结构剪枝。
/// 两侧必须使用同一函数；不改变角色、顺序与非空正文约束。
pub fn normalize_visible_text(text: &str) -> String {
    let cleaned = text
        .lines()
        .filter(|line| !is_table_separator_line(line))
        // 只去掉原始行首已经验证的 `- ` 列表标记。普通正负号仍属于正文。
        // 段首普通缩进与 UIA 空白一起在下方折叠，不参与正负号判定。
        .map(|line| line.strip_prefix("- ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = String::new();
    let mut chars = cleaned.chars().peekable();
    let mut line_start = true;
    while let Some(c) = chars.next() {
        if c == '\n' || c == '\r' {
            line_start = true;
            out.push(' ');
            continue;
        }
        // Markdown 链接：[label](url) → label
        if c == '[' {
            let mut look = chars.clone();
            let mut label = String::new();
            let mut closed = false;
            for x in look.by_ref() {
                if x == ']' {
                    closed = true;
                    break;
                }
                label.push(x);
            }
            if closed && look.peek() == Some(&'(') {
                look.next();
                let mut depth = 1usize;
                let mut closed_paren = false;
                for x in look.by_ref() {
                    if x == '(' {
                        depth += 1;
                    } else if x == ')' {
                        depth -= 1;
                        if depth == 0 {
                            closed_paren = true;
                            break;
                        }
                    }
                }
                if closed_paren {
                    out.extend(
                        simple_link_label(&label)
                            .unwrap_or(&label)
                            .chars()
                            .filter(|&ch| !drops_inline_character(ch)),
                    );
                    // 链接后若是段间换行，UIA 会把下一段直接拼在标签后；若仍按
                    // 换行折叠成空格，会多出一个字符。仅在空白串**含换行**时
                    // 跳过；同一行 `[link] 后文` 的空格保留。
                    let mut after = look.clone();
                    let mut saw_newline = false;
                    while let Some(next) = after.peek().copied() {
                        if next == '\n' || next == '\r' {
                            saw_newline = true;
                            after.next();
                        } else if next.is_whitespace() {
                            after.next();
                        } else {
                            break;
                        }
                    }
                    chars = if saw_newline { after } else { look };
                    line_start = saw_newline;
                    continue;
                }
            }
        }
        // 图片：![alt](url) → 丢弃
        if c == '!' && chars.peek() == Some(&'[') {
            let mut look = chars.clone();
            let mut closed = false;
            for x in look.by_ref() {
                if x == ']' {
                    closed = true;
                    break;
                }
            }
            if closed && look.peek() == Some(&'(') {
                look.next();
                let mut depth = 1usize;
                let mut closed_paren = false;
                for x in look.by_ref() {
                    if x == '(' {
                        depth += 1;
                    } else if x == ')' {
                        depth -= 1;
                        if depth == 0 {
                            closed_paren = true;
                            break;
                        }
                    }
                }
                if closed_paren {
                    chars = look;
                    continue;
                }
            }
        }
        // HTML 标签：<tag> → 丢弃
        if c == '<' {
            let mut look = chars.clone();
            let mut closed = false;
            for x in look.by_ref() {
                if x == '>' {
                    closed = true;
                    break;
                }
            }
            if closed {
                chars = look;
                continue;
            }
        }
        if c == '|' {
            // Markdown 表格的单元格在 UIA 里是无分隔拼接；去掉管道及紧邻空白，
            // 让表头/单元格之间与渲染文本一致。
            while out.ends_with(' ') {
                out.pop();
            }
            while chars.peek().is_some_and(|next| next.is_whitespace()) {
                chars.next();
            }
            line_start = false;
            continue;
        }
        if drops_inline_character(c) {
            continue;
        }
        if c == '>' && line_start {
            continue;
        }
        if c.is_whitespace() {
            out.push(' ');
            line_start = false;
            continue;
        }
        out.push(c);
        line_start = false;
    }
    let s = out.split_whitespace().collect::<Vec<_>>().join(" ");
    // UIA 把段间换行渲染成独立文本片段后再拼接，源文档的段间空格会消失；
    // 中文全角标点后的空白在可见语义上是排版噪声，两侧统一收紧。
    let mut compact = String::with_capacity(s.len());
    for c in s.chars() {
        if c == ' ' {
            if compact
                .chars()
                .last()
                .is_some_and(|prev| matches!(prev, '。' | '！' | '？' | '；' | '：' | '，' | '、'))
            {
                continue;
            }
            compact.push(c);
            continue;
        }
        if matches!(c, '。' | '！' | '？' | '；' | '：' | '，' | '、') {
            while compact.ends_with(' ') {
                compact.pop();
            }
        }
        compact.push(c);
    }
    compact.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 请求侧：来自已配对请求的 thread ID。
///
/// **绝不允许**从当前窗口标题、侧栏行文本或深链返回值倒推填充。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedTarget {
    /// 请求携带的线程 ID（配对卡片里的合法 UUID）。
    pub thread_id: String,
    /// 请求所属项目的 cwd（`threads.cwd` 原值）。
    pub workspace_key: String,
    /// 目标标题哈希（`sha256_prefix12(threads.title)`）。
    ///
    /// 用 [`NonBlankDigest`]：空白标题无法参与同名比对，否则所有空标题线程会互相
    /// 撞成歧义或互相冒充。
    pub title_hash: NonBlankDigest,
    /// 项目标签哈希（`sha256_prefix12(项目目录名)`）。
    pub project_label_hash: NonBlankDigest,
}

impl ExpectedTarget {
    /// 请求字段是否完整可用。**任何一项空白都不许继续**。
    pub fn is_complete(&self) -> bool {
        !self.thread_id.trim().is_empty()
            && !self.workspace_key.trim().is_empty()
            && self.title_hash != NonBlankDigest::missing_title()
    }
}

/// 宿主身份：必须来自**进程实时查询**，不得来自被观测帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedHost {
    pub pid: u32,
    /// 启动时刻换算的代际（epoch 秒）。0 = 未取得。
    pub launch_generation: u64,
    /// 登录会话（Windows 下为 Session ID）。0 = 未取得。
    pub login_session: u64,
}

impl ClaimedHost {
    /// 三个字段都非零才算完整身份。零值不是"未知"，是"没有证据"。
    pub fn is_complete(&self) -> bool {
        self.pid != 0 && self.launch_generation != 0 && self.login_session != 0
    }
}

/// 批准时的窗口凭据：宿主身份 + **窗口实例代际**。
///
/// 只比宿主不够——同一进程内关掉旧窗口再开新窗口，`pid` 与启动时刻都不变，
/// 但那是另一个窗口实例，此前观测到的一切都必须作废。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedWindow {
    pub host: ClaimedHost,
    /// 批准时的窗口实例代际。
    pub window_generation: u64,
}

impl ApprovedWindow {
    pub fn is_complete(&self) -> bool {
        self.host.is_complete() && self.window_generation != 0
    }
}

/// 内容区一条消息的角色。只区分问答两侧，不引入其它角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ContentRole {
    User,
    Assistant,
}

/// 一条**已完整结束**消息的内容指纹（不含正文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentFingerprint {
    pub role: ContentRole,
    /// 正文摘要。`NonBlankDigest` 无法表达空正文，见其文档。
    pub text_hash: NonBlankDigest,
}

impl ContentFingerprint {
    /// 在连续序列中保留不可跨越的边界，也保留较早段落用于检查分叉和重复。
    pub(crate) fn boundary() -> Self {
        Self {
            role: ContentRole::Assistant,
            text_hash: NonBlankDigest(MessageDigest([0; MessageDigest::LEN]), DigestKind::Boundary),
        }
    }

    /// 这条记录的可见含义不明。不能拼接它前后的正文，也不能据此排除竞争线程。
    pub(crate) fn uncertain(role: ContentRole) -> Self {
        Self {
            role,
            text_hash: NonBlankDigest(
                MessageDigest([0; MessageDigest::LEN]),
                DigestKind::Uncertain,
            ),
        }
    }

    pub(crate) fn is_uncertain(self) -> bool {
        self.text_hash.1 == DigestKind::Uncertain
    }

    pub(crate) fn is_boundary(self) -> bool {
        self.text_hash.1 == DigestKind::Boundary
    }

    pub(crate) fn is_visible_gap(self) -> bool {
        self.is_boundary() || self.is_uncertain()
    }

    /// 从消息正文构造。空白正文 → `None`（该条不足以作为证据）。
    ///
    /// 使用可见正文归一化摘要：UIA 读到的是渲染文本，rollout 存的是 Markdown
    /// 源；两者在空白、强调/代码标记、链接与常见操作标签上不同，但对位所需
    /// 的角色、顺序和正文内容相同。
    pub fn of_message(role: ContentRole, text: &str) -> Option<Self> {
        NonBlankDigest::of_rendered_message(text).map(|text_hash| Self { role, text_hash })
    }

    /// 从 UIA 观测到的消息正文构造（额外剔除气泡尾部的界面元数据）。
    pub fn of_uia_message(role: ContentRole, text: &str) -> Option<Self> {
        NonBlankDigest::of_uia_visible_text(text).map(|text_hash| Self { role, text_hash })
    }
}

// ============================================================
// 内容区结构观测 → 尾段判定（T3，2026-12-02）
// ============================================================
//
// # 为什么需要「节点观测层」
//
// 旧生产入口 `proven_content_tail` 要么返回空占位，要么只能交出一份已经拼好的
// `ContentFingerprint` 数组。后者抹掉了"这些指纹从哪种节点结构读来"的依据：
// 正文里出现"你说："也会拼出一条 User，历史中段与尾部无法区分，问答卡前后
// 可能被拼成连续普通问答。本节的类型保留**判定所需的节点层事实**（容器层级、
// 角色来源、容器内正文摘要、顺序、末端边界、虚拟化/缺口、采样序号），再交给
// 唯一一个纯分类器 [`classify_content_tail`]。
//
// # 字段来源（必须如实区分真实脱敏观测与合成反例）
//
// 真实来源（2026-11-29 / 2026-12-01 / 2026-12-02，Store 26.1120.6357.0）：
// * 正文必须从 Text 控件的 `TextPattern.DocumentRange().GetText(-1)` 读取；
//   `CurrentName` 常是占位字面量 `text`；
// * 消息气泡尾部可能拼有界面元数据（`16:20`、`用时 2分钟 5秒`、
//   `最新一条回复`），由 `normalize_uia_visible_text` 只在行尾剔除；
// * 角色在当前构建只以正文 Text 锚（`你说：` / `ChatGPT 说：`）出现，
//   **没有**可用的控件层角色结构（549 节点 GUID 命中 0）；
// * 问答卡是结构边界：历史侧遇到带非空 `questions` 的 agentMessage 会丢弃
//   卡片及其之前全部消息；
// * 侧栏行没有选中态/GUID；主 Document 是唯一 `RootWebArea`，名字是应用名。
//
// 仅有合成反例覆盖（不得当作真实样本）：消息容器的父子关系与顺序、
// 独立底边证据（`TailBoundaryObservation`）、虚拟化/缺口状态
// （`ContentGapState`）、控件层角色标记（`RoleEvidenceSource::StructuralControl`）。
// 这些字段的判据由计划 T3 定义，但目标构建尚未取得授权结构样本回放。
//
// # 证明边界
//
// 分类器只回答"这份节点观测是否构成连续尾段候选"。它**不**证明线程身份；
// 线程身份仍需 [`preflight_target`] + [`prove_target`] 的正式尾部排他对位。
// `scroll_at_end` 只是佐证：结构末子节点 + 正式尾部排他二者缺一不可。

/// 容器角色的来源。证明只接受控件/结构层。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RoleEvidenceSource {
    /// 控件/结构层的已取证标记（AutomationId / ClassName 的精确 token）。
    StructuralControl,
    /// 只由正文里的 `你说：/ChatGPT 说：` 锚字样推断——伪角色，必须拒绝。
    TextAnchorOnly,
    /// 没有取得任何角色来源（如当前目标构建）。
    Unavailable,
}

impl RoleEvidenceSource {
    pub fn code(self) -> &'static str {
        match self {
            Self::StructuralControl => "structural_control",
            Self::TextAnchorOnly => "text_anchor_only",
            Self::Unavailable => "unavailable",
        }
    }
}

/// 控件层结构边界标记的类型（问答卡/审批/工具）。
///
/// 与 [`ListChildKind`] 分开：档案里登记的是"哪个标记意味着哪种边界"，
/// 分类器消费的是"这个直接子节点最终被分成哪一类"。两者不隐式互换。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageContainerKind {
    /// 问答卡（AskUserQuestion 一类结构边界）。
    QuestionCard,
    /// 审批卡。
    ApprovalCard,
    /// 工具调用/结果卡片。
    Tool,
}

impl MessageContainerKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::QuestionCard => "question_card",
            Self::ApprovalCard => "approval_card",
            Self::Tool => "tool",
        }
    }

    pub fn as_list_child_kind(self) -> ListChildKind {
        match self {
            Self::QuestionCard => ListChildKind::QuestionCard,
            Self::ApprovalCard => ListChildKind::ApprovalCard,
            Self::Tool => ListChildKind::Tool,
        }
    }
}
///
/// **只作诊断**。当前目标构建没有控件层角色结构，正文锚是唯一可见的角色线索；
/// 但正文同样可能包含这些字样（伪角色），因此分类器在任何位置看到只由正文锚
/// 推出的角色都会拒绝（[`ContentTailVerdict::RoleFromTextRejected`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TextAnchorKind {
    User,
    Assistant,
}

impl TextAnchorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::User => "user_anchor",
            Self::Assistant => "assistant_anchor",
        }
    }
}

/// 消息列表**全部直接子节点**的分类（先保留，再分类）。
///
/// 分类顺序固定：控件层装饰标记 → 控件层边界标记 → 控件层角色标记（消息）→
/// 无正文占位/屏外/读取不完整（缺口）→ 其余（未知）。只有 [`Self::Decoration`]
/// 允许被跳过；其余任何非消息项都会截断连续尾段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ListChildKind {
    /// 已证普通正式消息容器（控件层角色标记 + 可读正文）。
    Message,
    /// 已证装饰（控件层装饰标记）：唯一允许跳过的子节点。
    Decoration,
    /// 问答卡（AskUserQuestion 一类结构边界）。
    QuestionCard,
    /// 审批卡。
    ApprovalCard,
    /// 工具调用/结果卡片。
    Tool,
    /// 无正文占位、屏外/未物化或正文读取不完整。
    Gap,
    /// 结构无法归类（含只有正文锚候选、没有控件层标记）。
    Unknown,
}

impl ListChildKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Decoration => "decoration",
            Self::QuestionCard => "question_card",
            Self::ApprovalCard => "approval_card",
            Self::Tool => "tool",
            Self::Gap => "gap",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_boundary(self) -> bool {
        matches!(self, Self::QuestionCard | Self::ApprovalCard | Self::Tool)
    }
}

/// 列表一个直接子节点的节点层观测。正文只保留摘要与长度，不持有原文。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MessageContainerObservation {
    /// 同帧容器实例标识（RuntimeId/属性摘要，不含原值）。
    pub container_id: String,
    /// 所属消息列表容器标识。
    pub parent_id: Option<String>,
    /// 该子节点在**列表全部直接子节点**中的兄弟序号（必须严格递增）。
    pub order: u32,
    /// 分类结果。
    pub kind: ListChildKind,
    /// 结构层角色；无结构证据时为 `None`。
    pub role: Option<ContentRole>,
    pub role_source: RoleEvidenceSource,
    /// 容器内 `TextPattern` 正文摘要（12 位小写 hex）；`None` = 读不到或空白。
    ///
    /// 回放样本直接写 hex，避免把内部摘要类型暴露到 JSON。
    pub body_digest_hex: Option<String>,
    /// 容器内归一化正文长度（诊断用，不参与证明）。
    pub body_len: usize,
    /// 容器是否位于屏外（虚拟化）。
    pub offscreen: bool,
    /// 容器内全部 Text 正文是否读取完成。
    pub text_complete: bool,
    /// 诊断：子树正文里的角色锚候选。绝不作为角色证据。
    #[serde(default)]
    pub text_anchor: Option<TextAnchorKind>,
}

/// 观测范围内的缺口状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ContentGapState {
    /// 枚举完整、观测范围内无缺口。
    Clean,
    /// 枚举/读取失败或预算触顶，不能声称连续。
    Incomplete,
    /// 观测范围内存在屏外/未物化容器（虚拟化）。
    Virtualized,
    /// 容器顺序不连续或节点被复用。
    BrokenOrder,
    /// 列表直接子节点里有无法分类、无结构证据或读取不完整的项：
    /// 这是尾段中间的结构缺口，不是"枚举失败"，但同样不能拼接。
    Unclassified,
}

impl ContentGapState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Incomplete => "incomplete",
            Self::Virtualized => "virtualized",
            Self::BrokenOrder => "broken_order",
            Self::Unclassified => "unclassified",
        }
    }
}

/// 末端边界观测。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TailBoundaryObservation {
    /// 结构事实：最后一个正文容器的直接子节点之后没有任何兄弟节点
    /// （列表子节点已完整枚举）。这是底边证据的结构半边。
    pub last_container_is_last_child: bool,
    /// 滚动位置是否到底：`Some(true)` 到底、`Some(false)` 不在底、`None` 读不到。
    /// **只是佐证**；单独为 true 不足以证明尾部。
    pub scroll_at_end: Option<bool>,
    /// 观测到的正文容器之后是否还有正文容器（虚拟化/屏外消息）。
    pub messages_below_viewport: usize,
}

/// 一次内容区结构观测（节点层）。生产、回放与只读诊断共用。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContentTailObservation {
    /// 主内容 `RootWebArea` 是否唯一识别。
    pub document_recognized: bool,
    /// 消息列表容器标识；`None` = 结构未识别。
    pub list_container_id: Option<String>,
    /// 列表直接子节点是否完整枚举（任何子/兄弟枚举失败或预算触顶 → false）。
    pub list_children_complete: bool,
    /// 按文档顺序观测到的消息容器。
    pub containers: Vec<MessageContainerObservation>,
    pub gap: ContentGapState,
    pub boundary: TailBoundaryObservation,
    /// composer 子树是否按实例身份恰好排除一次。
    pub composer_excluded: bool,
    /// 枚举/读取整体是否完整。
    pub enumeration_complete: bool,
    /// 观测所属宿主 PID（0 = 回放样本未填；判据不使用，仅供诊断/取证）。
    #[serde(default)]
    pub host_pid: u32,
    /// 观测所属窗口实例代际（0 = 回放样本未填；判据不使用）。
    #[serde(default)]
    pub window_generation: u64,
    /// 采样序号（0 = 没有采样记录，不得作为证据）。
    pub sample_seq: u64,
}

/// 结构观测的判读结果。至少区分结构未识别、非尾部、中段缺口、已证连续尾段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentTailVerdict {
    /// 没有采样记录（序号为 0）。
    NoSampleRecorded,
    /// 主 Document / 消息列表 / 容器父子关系 / 角色结构无法识别。
    StructureUnrecognized,
    /// 结构成立但没有任何消息容器（空树）。
    EmptyTree,
    /// 枚举或正文读取不完整。
    EnumerationIncomplete,
    /// 角色只由正文锚字样推断（伪角色）。
    RoleFromTextRejected,
    /// 容器实例复用或顺序不连续。
    NodeReuseOrOrderBroken,
    /// 观测段没有触及活动末端（不在底部、下方仍有消息）。
    NotTail,
    /// 观测范围内存在缺口（虚拟化/问答卡/审批/工具/未知容器），不可拼接。
    MidGap,
    /// 已证连续尾段。只有这一支产出指纹。
    ProvenContiguousTail(Vec<ContentFingerprint>),
}

impl ContentTailVerdict {
    /// 稳定诊断码。不是写入许可。
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoSampleRecorded => "content_no_sample",
            Self::StructureUnrecognized => "content_structure_unrecognized",
            Self::EmptyTree => "content_empty_tree",
            Self::EnumerationIncomplete => "content_enumeration_incomplete",
            Self::RoleFromTextRejected => "content_role_from_text_rejected",
            Self::NodeReuseOrOrderBroken => "content_node_reuse_or_order_broken",
            Self::NotTail => "content_not_tail",
            Self::MidGap => "content_mid_gap",
            Self::ProvenContiguousTail(_) => "content_tail_proven",
        }
    }

    /// 只有已证连续尾段才交出指纹；其余分支一律 `None`。
    pub fn proven_fingerprints(&self) -> Option<&[ContentFingerprint]> {
        match self {
            Self::ProvenContiguousTail(fingerprints) => Some(fingerprints),
            _ => None,
        }
    }
}

/// 唯一的尾段分类器：生产、结构样本回放与只读诊断必须共用本函数。
///
/// 输入是节点观测层，不是已构造好的 `ContentFingerprint` 数组；摘要与角色在
/// 这里才被组装成指纹。任何一项结构事实不成立都拒绝，绝不为凑长度放宽：
/// * 角色必须来自控件/结构层；正文锚字样（`你说：`）直接判伪角色；
/// * 容器父子关系必须指向同一列表、实例不重复、顺序严格递增；
/// * 任何屏外/虚拟化容器、问答卡/审批/工具/未知容器都是中段缺口；
/// * 底边必须有结构末子节点证据；`scroll_at_end=Some(false)` 直接判非尾部，
///   `None` 只表示缺少佐证，由 `prove_target` 的正式尾部排他补齐。
///
/// # 分类顺序（任务 2 反例纪律）
///
/// 输入是列表**全部直接子节点**（先保留、后分类），不是已被筛过的消息序列。
/// 判定顺序固定：
///
/// 1. 任一子节点带**正文伪角色**（`TextAnchorOnly`）→ 直接拒绝（`你说：` 出现在
///    正文里也不能变成角色）；
/// 2. 结构/枚举事实不完整 → 拒绝；
/// 3. 实例复用或兄弟序号不连续 → 拒绝；
/// 4. 从**第一个在屏子节点**开始组成尾段：已证装饰允许跳过，其余必须是已证消息；
///    任一缺口/未知/卡片/工具/审批落在尾段内 → `MidGap`；
///    尾段之前的屏外旧消息不参与，也不否决实际完整的最新尾段；
/// 5. 底部还要求完整兄弟链（末项就是列表最后一个子节点）且未观测到屏外下方消息。
pub fn classify_content_tail(observation: &ContentTailObservation) -> ContentTailVerdict {
    if observation.sample_seq == 0 {
        return ContentTailVerdict::NoSampleRecorded;
    }
    if !observation.document_recognized
        || observation.list_container_id.is_none()
        || !observation.composer_excluded
    {
        return ContentTailVerdict::StructureUnrecognized;
    }
    if observation.containers.is_empty() {
        return ContentTailVerdict::EmptyTree;
    }
    // 正文伪角色必须单独拒绝：它不是"结构未识别"的一种，而是被禁止的证据来源。
    // 即使它出现在装饰/屏外项上也要拒绝——"正文里出现 `你说：`"本身不是结构事实。
    if observation
        .containers
        .iter()
        .any(|container| container.role_source == RoleEvidenceSource::TextAnchorOnly)
    {
        return ContentTailVerdict::RoleFromTextRejected;
    }
    if !observation.enumeration_complete
        || !observation.list_children_complete
        || matches!(observation.gap, ContentGapState::Incomplete)
        || observation
            .containers
            .iter()
            .any(|container| !container.text_complete)
    {
        return ContentTailVerdict::EnumerationIncomplete;
    }
    // 先对**全部直接子节点**做实例/顺序/父子一致性检查。
    let mut seen = std::collections::BTreeSet::new();
    let mut previous_order: Option<u32> = None;
    for container in &observation.containers {
        if container.container_id.trim().is_empty()
            || !seen.insert(container.container_id.as_str())
            || previous_order.is_some_and(|previous| container.order <= previous)
            || container.parent_id.as_deref() != observation.list_container_id.as_deref()
        {
            return ContentTailVerdict::NodeReuseOrOrderBroken;
        }
        previous_order = Some(container.order);
    }
    if matches!(observation.gap, ContentGapState::BrokenOrder) {
        return ContentTailVerdict::NodeReuseOrOrderBroken;
    }
    if matches!(observation.gap, ContentGapState::Unclassified) {
        return ContentTailVerdict::MidGap;
    }
    if matches!(observation.gap, ContentGapState::Virtualized) {
        return ContentTailVerdict::MidGap;
    }

    // 尾段 = 从第一个**在屏**子节点起（跳过开头的屏外旧消息与装饰）。
    // 屏外旧消息只说明视口上方还有更早内容；它们不与尾段拼接，也不否决尾段。
    let mut segment: Vec<&MessageContainerObservation> = Vec::new();
    let mut segment_started = false;
    for container in &observation.containers {
        match container.kind {
            ListChildKind::Decoration if !segment_started => {
                // 开头的已证装饰不参与尾段。
                continue;
            }
            ListChildKind::Decoration => {
                // 尾段中间的已证装饰可以跳过，但保留其存在（不拼接正文）。
                continue;
            }
            ListChildKind::Message => {
                if container.offscreen && !segment_started {
                    // 视口上方的旧消息：不在本帧可见尾段内。
                    continue;
                }
                if container.offscreen {
                    // 尾段中间/末尾的屏外项：下方或中间内容未读，保留未知。
                    return ContentTailVerdict::MidGap;
                }
                segment_started = true;
                segment.push(container);
            }
            ListChildKind::QuestionCard
            | ListChildKind::ApprovalCard
            | ListChildKind::Tool
            | ListChildKind::Gap
            | ListChildKind::Unknown => {
                if container.offscreen && !segment_started {
                    // 视口**上方**的旧内容（含虚拟化占位/未知项）：不在本帧
                    // 可见尾段内，不拼接也不否决最新尾段。
                    continue;
                }
                // 在屏的缺口/未分类/卡片落在尾段之前或中间：尾段不连续。
                return ContentTailVerdict::MidGap;
            }
        }
    }
    if segment.is_empty() {
        // 全部是装饰或屏外旧消息：没有可证尾段。
        return ContentTailVerdict::NotTail;
    }
    if observation.boundary.messages_below_viewport > 0
        || !observation.boundary.last_container_is_last_child
        || observation.boundary.scroll_at_end == Some(false)
    {
        return ContentTailVerdict::NotTail;
    }
    let mut fingerprints = Vec::with_capacity(segment.len());
    for container in segment {
        let Some(role) = container.role else {
            return ContentTailVerdict::StructureUnrecognized;
        };
        if container.role_source != RoleEvidenceSource::StructuralControl {
            return ContentTailVerdict::StructureUnrecognized;
        }
        let Some(hex) = container.body_digest_hex.as_deref() else {
            return ContentTailVerdict::MidGap;
        };
        // 回放里的非法 hex/非正文占位不能当作正文摘要。
        let Some(digest) = NonBlankDigest::from_visible_hex(hex) else {
            return ContentTailVerdict::MidGap;
        };
        fingerprints.push(ContentFingerprint {
            role,
            text_hash: digest,
        });
    }
    ContentTailVerdict::ProvenContiguousTail(fingerprints)
}

// ============================================================
// 原始结构帧：版本化导出 → 无 COM 离线回放（任务 1）
// ============================================================
//
// # 为什么要先导出再投影
//
// 旧诊断只在"profile 已匹配、正文子树已过滤、列表已选中"之后给出结论：目标
// 构建没有角色标记时，导出物里连"为什么判不出来"的节点事实都不剩。本层把
// **有界帧**（节点 id/父 id/兄弟序号/控件类型/安全结构 token/读取状态/屏外/
// 滚动观测/正文对齐摘要）先落成版本化 JSON，再让投影、分类、线程对位在同一份
// 文件上重跑。导出成功允许语义未知；"格式有效"与"语义已证"分开报告。
//
// # 不导出的东西（硬约束）
//
// * 窗口标题、任意 `Name`/ARIA 全串、`RuntimeId` 原值；
// * 正文原文（只留 `sha256_prefix12` 对齐摘要与归一化长度）；
// * 真实线程 ID（正式历史按本机别名 A/B 记录角色/顺序/摘要/代际/记录边界）；
// * 用户路径、命令行、进程 ID（合成样本用 0；真实采集只留包族/精确版本）。
//
// 结构 token 只允许有界 ASCII 片段（`AutomationId` 全等或 `ClassName` 单个
// token 全等）。超长/非 ASCII/含路径分隔符的 token 一律导出为 `null`，只把
// "读到了但不可安全导出"记成计数——比较时它本来也不可能等于安全 token。

/// 原始结构帧文件的 schema 名。未知 schema 必须拒绝，不能按"新版本"猜。
pub const RAW_FRAME_SCHEMA: &str = "tuvis.uia.raw-frame";
/// 当前导出格式版本。未知版本 / 更高版本必须给原因并拒绝。
pub const RAW_FRAME_VERSION: u32 = 1;
/// 单文件字节上限（含 JSON 语法开销）。超预算给原因，不解析。
pub const MAX_RAW_FRAME_BYTES: usize = 2 * 1024 * 1024;
/// 单帧节点数上限（与生产枚举预算同量级）。
pub const MAX_RAW_FRAME_NODES: usize = 6000;
/// 单文件帧数上限。
pub const MAX_RAW_FRAME_FRAMES: usize = 16;
/// 结构 token 的最大长度。
pub const MAX_STRUCTURAL_TOKEN_LEN: usize = 64;

/// 结构 token 是否可安全导出/比较。
///
/// 允许字母数字与 `_-.:/=`（Tailwind 风格类名与 `RootWebArea` 一类 id）；其余
/// 字符（空白、引号、反斜杠、路径分隔符、非 ASCII）一律拒绝。拒绝不是"读失败"：
/// 它只说明该属性不能作为可比较的结构证据。`:` 只允许出现在不以盘符/UNC 形态
/// 开头的位置——token 里出现完整路径同样不可信。
pub fn is_safe_structural_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_STRUCTURAL_TOKEN_LEN
        && value.is_ascii()
        && value.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':' | '/' | '=')
        })
        // 排除盘符 / UNC / 绝对路径形态。
        && !value.starts_with('/')
        && !value.starts_with('\\')
        && !(value.len() >= 2 && value.as_bytes()[1] == b':')
}

/// 帧别名：`A`/`B`/`frame-1` 一类本机别名，不接受任意字符串。
pub fn is_safe_frame_alias(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 16
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
}

/// 档案标识与帧别名分别约束，允许较长的版本化档案名。
pub fn is_safe_profile_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// 包版本形状：至少三段、每段全数字（防把别的属性误当版本）。
pub fn is_safe_package_version(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    (3..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()))
}

/// 摘要形状：恰 12 位小写 hex、纯 ASCII。
pub fn is_safe_digest_hex(value: &str) -> bool {
    value.len() == MessageDigest::LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// 完整 SHA-256 摘要形状：恰 64 位小写 hex、纯 ASCII。
pub fn is_safe_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// 任意字节的完整 SHA-256（64 位小写 hex）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 任意字节的 `sha256_prefix12`（前 6 字节 → 12 位小写 hex）。
pub fn sha256_prefix12_of_bytes(bytes: &[u8]) -> String {
    sha256_hex(bytes).chars().take(12).collect()
}

/// 有序 A/B 批准范围的脱敏绑定摘要（sha256 hex）。
///
/// 摘要字节域严格为
/// `b"tuvis/uia-scope-binding/v1\0" + threads[0] + b"\0" + threads[1]`：
/// 域前缀与 NUL 分隔固定，**顺序即绑定语义**（交换 A/B 会得到不同摘要）。
/// 输出只含不可逆摘要，不会泄露真实线程 ID。
pub fn scope_binding_digest(threads: &[String; 2]) -> String {
    let mut bytes = b"tuvis/uia-scope-binding/v1\0".to_vec();
    bytes.extend_from_slice(threads[0].as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(threads[1].as_bytes());
    sha256_hex(&bytes)
}

/// 当前进程 exe 全字节 sha256 hex；读不到返回 None。
///
/// 只读本机文件（不返回路径、不写文件），用于让冻结 exe 在采集身份里自证
/// 工具身份（[`RawCaptureIdentity::tool_sha256`]）。读失败一律 `None`，
/// 不猜、不回退到其它路径。
pub fn current_exe_sha256() -> Option<String> {
    let path = std::env::current_exe().ok()?;
    let bytes = std::fs::read(path).ok()?;
    Some(sha256_hex(&bytes))
}

/// 从完整前缀 SHA-256（hex）推导 `RawFormalGeneration.prefix_digest` 域。
///
/// 与 `codex_desktop_uia_support::raw_history_record` 同一做法：对 32 字节
/// 前缀再做一次 SHA-256，取前 6 字节。这样夹读里的完整摘要与历史记录里的
/// 12 位摘要属于**同一摘要域**，可相互核对。
pub fn derived_prefix_digest_from_sha256_hex(prefix_sha256_hex: &str) -> Option<String> {
    if !is_safe_sha256_hex(prefix_sha256_hex) {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (index, chunk) in prefix_sha256_hex.as_bytes().chunks_exact(2).enumerate() {
        let high = (chunk[0] as char).to_digit(16)?;
        let low = (chunk[1] as char).to_digit(16)?;
        bytes[index] = ((high << 4) | low) as u8;
    }
    Some(sha256_hex(&bytes).chars().take(12).collect())
}

/// 档案声明是否非空（空档案 = `Empty` 且没有任何规则/标记/变体/来源/摘要）。
pub fn profile_is_declared(profile: &RawProfileDeclaration) -> bool {
    profile.mode != RawProfileMode::Empty
        || !profile.break_rules.is_empty()
        || !profile.role_markers.is_empty()
        || !profile.break_markers.is_empty()
        || !profile.decoration_markers.is_empty()
        || profile.ui_variant.is_some()
        || profile.expected_scope_origin.is_some()
        || profile.rule_digest.is_some()
        || profile.expected_scope_digest.is_some()
        || profile.build_registered
        || profile.replay_version != 0
}

/// 裸空采集档案：允许 `--assemble-raw` 用外部规则档案替换的唯一形态。
///
/// 裸空采集档案：没有任何规则/变体/来源/摘要声明，允许 `--assemble-raw`
/// 用外部规则档案替换。
///
/// 包身份可由采集工具写入内嵌档案（必须与 `capture`/`--expect-package`
/// 一致，由解析与组装分别核对），因此不作为“已声明规则”的判据；样本摘要
/// 仍必须为空（否则内嵌档案夹带了第二份样本绑定）。
pub fn profile_is_bare_empty(profile: &RawProfileDeclaration) -> bool {
    !profile_is_declared(profile)
        && profile.sample_digest.is_none()
        && profile.sample_digest_domain.is_none()
        && profile.expected_scope_digest.is_none()
}

/// 校验一份档案声明（内嵌或外部同一套规则）。
pub fn validate_profile_declaration(
    profile: &RawProfileDeclaration,
) -> Result<(), RawFrameRefusal> {
    if let Some(digest) = profile.sample_digest.as_deref() {
        if !is_safe_digest_hex(digest) {
            return Err(RawFrameRefusal::InvalidProfile {
                reason: "invalid_sample_digest".into(),
            });
        }
    }
    if let Some(domain) = profile.sample_digest_domain.as_deref() {
        if domain != RAW_SAMPLE_DIGEST_DOMAIN_SOURCE_FILE {
            return Err(RawFrameRefusal::InvalidProfile {
                reason: "unsupported_sample_digest_domain".into(),
            });
        }
        if profile.sample_digest.is_none() {
            return Err(RawFrameRefusal::InvalidProfile {
                reason: "sample_digest_missing_for_domain".into(),
            });
        }
    }
    if let Some(digest) = profile.rule_digest.as_deref() {
        if !is_safe_sha256_hex(digest) {
            return Err(RawFrameRefusal::InvalidProfile {
                reason: "invalid_rule_digest".into(),
            });
        }
        if !profile.rule_digest_matches() {
            return Err(RawFrameRefusal::RuleDigestMismatch);
        }
    }
    // 范围绑定摘要：旧样例缺字段（None）仍可诊断；有值时必须是完整 sha256。
    // 它不参与 `compute_rule_digest`，只约束与采集身份的逐字绑定。
    if let Some(digest) = profile.expected_scope_digest.as_deref() {
        if !is_safe_sha256_hex(digest) {
            return Err(RawFrameRefusal::InvalidProfile {
                reason: "invalid_expected_scope_digest".into(),
            });
        }
    }
    for marker in profile
        .role_markers
        .iter()
        .map(|marker| marker.token.as_str())
        .chain(
            profile
                .break_markers
                .iter()
                .map(|marker| marker.token.as_str()),
        )
        .chain(
            profile
                .decoration_markers
                .iter()
                .map(|marker| marker.token.as_str()),
        )
    {
        if !is_safe_structural_token(marker) {
            return Err(RawFrameRefusal::InvalidProfile {
                reason: "unsafe_profile_token".into(),
            });
        }
    }
    if let Some(profile_id) = profile.profile_id.as_deref() {
        if !is_safe_profile_id(profile_id) {
            return Err(RawFrameRefusal::InvalidProfile {
                reason: "unsafe_profile_id".into(),
            });
        }
    }
    // 同一 (attribute, token, layer) 只能有一个类别/角色：同时登记成 User 与
    // Assistant，或跨角色/边界/装饰类别复用，会让投影按声明顺序"择一"——这是
    // 未声明的歧义，档案直接判为不可用。
    if profile_has_conflicting_markers(profile) {
        return Err(RawFrameRefusal::InvalidProfile {
            reason: "conflicting_profile_markers".into(),
        });
    }
    Ok(())
}

/// 标记类别（冲突检查只关心"是否同一语义"）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkerCategory {
    RoleUser,
    RoleAssistant,
    Break(MessageContainerKind),
    Decoration,
}

/// 登记一个标记键；返回 `true` = 该键此前已登记为不同类别（冲突）。
fn note_marker_category<'a>(
    seen: &mut std::collections::BTreeMap<
        (RawMarkerAttribute, &'a str, Option<&'a str>),
        MarkerCategory,
    >,
    attribute: RawMarkerAttribute,
    token: &'a str,
    layer: Option<&'a str>,
    category: MarkerCategory,
) -> bool {
    // `None` 与显式 `list_child` 在投影里是同一层（[`marker_layer_at_list_child`]），
    // 冲突检查必须用同一键，否则同一 token 写成两种 layer 会绕过冲突检测。
    let layer = Some(layer.unwrap_or(RAW_MARKER_LAYER_LIST_CHILD));
    match seen.entry((attribute, token, layer)) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert(category);
            false
        }
        std::collections::btree_map::Entry::Occupied(entry) => *entry.get() != category,
    }
}

/// 档案里是否存在同一 `(attribute, token, layer)` 的跨角色/跨类别冲突。
fn profile_has_conflicting_markers(profile: &RawProfileDeclaration) -> bool {
    let mut seen: std::collections::BTreeMap<
        (RawMarkerAttribute, &str, Option<&str>),
        MarkerCategory,
    > = Default::default();
    let mut conflicting = false;
    for marker in &profile.role_markers {
        let category = match marker.role {
            ContentRole::User => MarkerCategory::RoleUser,
            ContentRole::Assistant => MarkerCategory::RoleAssistant,
        };
        conflicting |= note_marker_category(
            &mut seen,
            marker.attribute,
            &marker.token,
            marker.layer.as_deref(),
            category,
        );
    }
    for marker in &profile.break_markers {
        conflicting |= note_marker_category(
            &mut seen,
            marker.attribute,
            &marker.token,
            marker.layer.as_deref(),
            MarkerCategory::Break(marker.kind),
        );
    }
    for marker in &profile.decoration_markers {
        conflicting |= note_marker_category(
            &mut seen,
            marker.attribute,
            &marker.token,
            marker.layer.as_deref(),
            MarkerCategory::Decoration,
        );
    }
    conflicting
}

/// 解析外部待验证规则文件（与帧内 `profile` 同 schema）。
pub fn parse_profile_declaration(raw: &str) -> Result<RawProfileDeclaration, RawFrameRefusal> {
    if raw.len() > MAX_RAW_FRAME_BYTES {
        return Err(RawFrameRefusal::TooLarge {
            bytes: raw.len(),
            limit: MAX_RAW_FRAME_BYTES,
        });
    }
    let profile: RawProfileDeclaration =
        serde_json::from_str(raw).map_err(|_| RawFrameRefusal::InvalidJson)?;
    validate_profile_declaration(&profile)?;
    Ok(profile)
}

/// 校验档案与采集身份的包族/精确版本绑定。
///
/// `require_digest_binding` = 正式绑定（外部待验证档案或声明了样本摘要域）：
/// 还要求 `rule_digest` 存在且一致、`sample_digest_domain` 已声明、且
/// `sample_digest == sha256_prefix12(源文件字节)`。旧样例走非严格路径，只做
/// 包身份绑定（缺字段只诊断）。
pub fn bind_profile_to_capture(
    capture: &RawCaptureIdentity,
    profile: &RawProfileDeclaration,
    require_digest_binding: bool,
    source: Option<&str>,
) -> Result<(), RawFrameRefusal> {
    if !profile_is_declared(profile) {
        return Ok(());
    }
    validate_profile_declaration(profile)?;
    let (Some(capture_family), Some(capture_version)) = (
        capture.package_family.as_deref(),
        capture.package_version.as_deref(),
    ) else {
        return Err(RawFrameRefusal::CapturePackageUnrecorded);
    };
    let Some(declared_family) = profile.package_family.as_deref() else {
        return Err(RawFrameRefusal::PackageMismatch);
    };
    if !declared_family.eq_ignore_ascii_case(capture_family) {
        return Err(RawFrameRefusal::PackageMismatch);
    }
    if profile.package_build.as_deref() != Some(capture_version) {
        return Err(RawFrameRefusal::PackageMismatch);
    }
    if require_digest_binding {
        let Some(rule_digest) = profile.rule_digest.as_deref() else {
            return Err(RawFrameRefusal::RuleDigestMismatch);
        };
        if !is_safe_sha256_hex(rule_digest) || !profile.rule_digest_matches() {
            return Err(RawFrameRefusal::RuleDigestMismatch);
        }
        if profile.sample_digest_domain.as_deref() != Some(RAW_SAMPLE_DIGEST_DOMAIN_SOURCE_FILE) {
            return Err(RawFrameRefusal::SampleDigestUnbound);
        }
        let (Some(declared), Some(source)) = (profile.sample_digest.as_deref(), source) else {
            return Err(RawFrameRefusal::SampleDigestUnbound);
        };
        if declared != sha256_prefix12_of_bytes(source.as_bytes()) {
            return Err(RawFrameRefusal::SampleDigestMismatch);
        }
    }
    Ok(())
}

/// 校验正式验收矩阵声明。
pub fn validate_acceptance_matrix(matrix: &RawAcceptanceMatrix) -> Result<(), RawFrameRefusal> {
    if let Some(matrix_id) = matrix.matrix_id.as_deref() {
        if !is_safe_structural_token(matrix_id) {
            return Err(RawFrameRefusal::InvalidCapture {
                reason: "unsafe_matrix_id".into(),
            });
        }
    }
    if matrix.required_proven_targets.is_empty() {
        return Err(RawFrameRefusal::InvalidCapture {
            reason: "empty_matrix_proven_targets".into(),
        });
    }
    for alias in matrix
        .required_proven_targets
        .iter()
        .chain(matrix.required_rejected_targets.iter())
    {
        if !is_safe_frame_alias(alias) {
            return Err(RawFrameRefusal::InvalidAlias {
                alias: alias.clone(),
            });
        }
    }
    Ok(())
}

/// 帧导出结果。结构未识别也允许落盘，但必须如实标注。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RawExportStatus {
    /// 采集完成（语义是否已证由每帧 verdict 另行报告）。
    Captured,
    /// 采集到树但结构/枚举不完整：只作受限诊断事实。
    StructureUnknown,
    /// 采集失败，文件仍保留失败原因。
    CaptureFailed,
}

impl RawExportStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Captured => "captured",
            Self::StructureUnknown => "structure_unknown",
            Self::CaptureFailed => "capture_failed",
        }
    }
}

/// 帧的验收期望。`Any` 只报告；`Proven`/`Rejected` 参与验收模式退出码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RawFrameExpectation {
    Any,
    Proven,
    Rejected,
}

/// 节点读取状态。`Failed` 与"该属性不存在"严格区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RawReadStatus {
    Complete,
    /// 部分属性读取失败（例如 ClassName 读不到但 ControlType 读到了）。
    Partial,
    Failed,
}

impl RawReadStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }
}

/// 结构标记所在的属性。回放只比较这两种已登记来源。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum RawMarkerAttribute {
    /// `AutomationId` 全等。
    AutomationId,
    /// `ClassName` 按空白切分后的单个 token 全等。
    ClassToken,
}

impl RawMarkerAttribute {
    pub fn code(self) -> &'static str {
        match self {
            Self::AutomationId => "automation_id",
            Self::ClassToken => "class_token",
        }
    }
}

/// 标记所在的节点层级。`list_child` = 列表直接子节点；其余层级名必须显式登记，
/// 未登记的层级不得被当成同一层使用（"属性同名但层级不同"不是同一证据）。
pub const RAW_MARKER_LAYER_LIST_CHILD: &str = "list_child";

/// 标记层级是否被当前投影消费。
///
/// * `Some("list_child")`：列表直接子节点层——本投影唯一比较的层级；
/// * `None`：旧样例未写层级的兼容形态。投影只可能比较列表直接子节点，因此
///   "未写层级"只可解释为被比较的这一层；
/// * 其他层级：投影不消费，档案视为不可用（fail-closed）。
fn marker_layer_at_list_child(layer: &Option<String>) -> bool {
    layer
        .as_deref()
        .is_none_or(|layer| layer == RAW_MARKER_LAYER_LIST_CHILD)
}

/// 层级字段是否登记且合法：`None` 兼容旧样例，其余必须是安全 token 且等于
/// `list_child`。
fn marker_layer_registered(layer: &Option<String>) -> bool {
    match layer.as_deref() {
        None => true,
        Some(layer) => layer == RAW_MARKER_LAYER_LIST_CHILD && is_safe_structural_token(layer),
    }
}

/// 档案里的角色标记。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawRoleMarker {
    pub attribute: RawMarkerAttribute,
    pub token: String,
    pub role: ContentRole,
    /// 标记所在节点层级；登记后只在该层比较（见 [`RAW_MARKER_LAYER_LIST_CHILD`]）。
    #[serde(default)]
    pub layer: Option<String>,
}

/// 档案里的结构边界标记（问答卡/审批/工具）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawBreakMarker {
    pub attribute: RawMarkerAttribute,
    pub token: String,
    pub kind: MessageContainerKind,
    #[serde(default)]
    pub layer: Option<String>,
}

/// 档案里的已证装饰标记（唯一允许跳过的子节点）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawDecorationMarker {
    pub attribute: RawMarkerAttribute,
    pub token: String,
    #[serde(default)]
    pub layer: Option<String>,
}

/// 档案模式。空档案（`Empty`）必须能导出/回放，只是语义判不出来。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RawProfileMode {
    Empty,
    Registered,
}

/// 帧声明的 scope root 来源（双 UI 变体判别用）。
///
/// `ComposerAncestor` = scope root 是 composer 的某个祖先（两版布局都可见的
/// 旧口径）；`ComposerSiblingLca` = scope root 取自 composer 与消息列表的最近
/// 公共祖先的兄弟分支（Codex 版布局，composer 不在 scope 子树内）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawScopeRootOrigin {
    /// scope root 就是 composer 的祖先（ChatGPT 版布局）。
    ComposerAncestor,
    /// scope root 是 composer 与列表的兄弟分支 LCA（Codex 版布局）。
    ComposerSiblingLca,
}

impl RawScopeRootOrigin {
    /// 稳定码（不依赖 serde 变体名；参与档案来源声明与规则摘要）。
    pub fn code(self) -> &'static str {
        match self {
            Self::ComposerAncestor => "composer_ancestor",
            Self::ComposerSiblingLca => "composer_sibling_lca",
        }
    }
}

/// 双 UI 变体：同名官方应用的两套主内容区布局。
///
/// 两套布局的角色/边界标记语义不通用，因此档案必须声明适用变体，帧必须声明
/// scope root 来源；两者不匹配时投影不可用（fail-closed）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawUiVariant {
    /// ChatGPT 版布局：scope root 是 composer 祖先（或无声明）。
    ChatGpt,
    /// Codex 版布局：scope root 来自 composer 兄弟分支的 LCA。
    Codex,
}

impl RawUiVariant {
    /// 稳定码（不依赖 serde 变体名；`Some` 时参与规则摘要）。
    pub fn code(self) -> &'static str {
        match self {
            Self::ChatGpt => "chat_gpt",
            Self::Codex => "codex",
        }
    }

    /// 该变体是否接受给定的 scope root 来源声明。
    ///
    /// `ChatGpt` 接受 `None`（旧帧）与 `ComposerAncestor`；`Codex` 接受任一
    /// 显式来源（登记前尚未锁定具体拓扑），但永不接受 `None`（无来源旧帧）。
    /// 登记态的具体来源由档案 `expected_scope_origin` 精确锁定。
    pub fn matches_scope_origin(self, origin: Option<RawScopeRootOrigin>) -> bool {
        match self {
            Self::ChatGpt => matches!(origin, None | Some(RawScopeRootOrigin::ComposerAncestor)),
            Self::Codex => matches!(
                origin,
                Some(RawScopeRootOrigin::ComposerAncestor)
                    | Some(RawScopeRootOrigin::ComposerSiblingLca)
            ),
        }
    }
}

/// 回放装配的档案声明。生产档案登记仍在 Windows 层，这里是**同一份字段**的
/// 可序列化形式；合成档案只允许出现在测试注入与离线样例里。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawProfileDeclaration {
    pub mode: RawProfileMode,
    /// 档案 id（登记名，不含构建路径）。
    #[serde(default)]
    pub profile_id: Option<String>,
    /// 适用包族（例如官方 Store 族名）。
    #[serde(default)]
    pub package_family: Option<String>,
    /// 适用精确版本。
    #[serde(default)]
    pub package_build: Option<String>,
    /// 是否已按目标构建登记。
    #[serde(default)]
    pub build_registered: bool,
    /// 回放版本登记（与 [`RAW_FRAME_VERSION`] 独立：投影响应的是回放器版本）。
    #[serde(default)]
    pub replay_version: u32,
    /// 断点规则（稳定码；与生产档案同一字段形状）。
    #[serde(default)]
    pub break_rules: Vec<String>,
    #[serde(default)]
    pub role_markers: Vec<RawRoleMarker>,
    #[serde(default)]
    pub break_markers: Vec<RawBreakMarker>,
    #[serde(default)]
    pub decoration_markers: Vec<RawDecorationMarker>,
    /// 原始样本摘要（`sha256_prefix12`，用于绑定"这份档案看过哪份帧"）。
    #[serde(default)]
    pub sample_digest: Option<String>,
    /// 样本摘要的**声明域**。`None` = 旧样例/未声明（只诊断，不阻断）；
    /// `Some("source_file_sha256_prefix12")` = 摘要必须等于源文件字节的
    /// `sha256_prefix12`（外部待验证规则文件必须显式声明）。
    #[serde(default)]
    pub sample_digest_domain: Option<String>,
    /// 规则摘要（64 位小写 hex SHA-256）：由 `break_rules`、角色/边界/装饰标记
    /// 的规范序列计算。`None` = 旧样例（仅诊断，不阻断回放）；有值时 parser
    /// 必须重算一致，否则拒绝（`raw_frame_rule_digest_mismatch`）。
    ///
    /// 本批只落地字段与校验；把采集侧真正算出的摘要绑定进档案留待下一批。
    #[serde(default)]
    pub rule_digest: Option<String>,
    /// 采集范围绑定摘要（64 位小写 hex SHA-256）：与
    /// `RawCaptureIdentity::scope_binding` 同一摘要域（有序 A/B）。
    /// `None` = 旧样例/未绑定（仅诊断，不阻断回放）；有值时必须是安全 sha256，
    /// 否则 `raw_frame_invalid_profile`。
    ///
    /// **不参与** [`Self::compute_rule_digest`]：范围绑定不是结构规则，
    /// 规则摘要语义保持不变。
    #[serde(default)]
    pub expected_scope_digest: Option<String>,
    /// 双 UI 变体声明。`None` = 旧档案（只与无 scope 来源/`ComposerAncestor`
    /// 的帧兼容，与 [`RawUiVariant::ChatGpt`] 同口径，旧行为逐字节不变）；
    /// `Some` 时追加进规则摘要（`ui_variant` 域），并作为帧门禁：
    /// 帧的 `scope_root_origin` 必须匹配本声明，否则投影不可用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_variant: Option<RawUiVariant>,
    /// 登记后锁定的 scope root 来源（四帧必须与此逐字一致）。
    ///
    /// `None` = 未锁定（旧档案或仅规则档案）；`Some` 时参与规则摘要
    /// （`expected_scope_origin` 域），生产与四个正式校验入口精确匹配该来源，
    /// 禁止跨拓扑漂移。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_scope_origin: Option<RawScopeRootOrigin>,
}

/// `sample_digest` 的源文件摘要域：源文件原始字节的 `sha256_prefix12`。
pub const RAW_SAMPLE_DIGEST_DOMAIN_SOURCE_FILE: &str = "source_file_sha256_prefix12";

impl Default for RawProfileDeclaration {
    fn default() -> Self {
        Self {
            mode: RawProfileMode::Empty,
            profile_id: None,
            package_family: None,
            package_build: None,
            build_registered: false,
            replay_version: 0,
            break_rules: Vec::new(),
            role_markers: Vec::new(),
            break_markers: Vec::new(),
            decoration_markers: Vec::new(),
            sample_digest: None,
            sample_digest_domain: None,
            rule_digest: None,
            expected_scope_digest: None,
            ui_variant: None,
            expected_scope_origin: None,
        }
    }
}

impl RawProfileDeclaration {
    /// 空档案：允许导出/回放，但分类器不应认出角色。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 档案是否具备**可放行的结构读取能力**：登记、版本、标记（含节点层级）、
    /// 断点规则、回放版本、样本摘要全部齐备，且每个标记/规则都是安全 token。
    /// 缺一项都不是"可用"。
    pub fn is_usable(&self) -> bool {
        self.mode == RawProfileMode::Registered
            && self.build_registered
            && self.replay_version == RAW_FRAME_VERSION
            && self
                .sample_digest
                .as_deref()
                .is_some_and(is_safe_digest_hex)
            && !self.role_markers.is_empty()
            && !self.break_rules.is_empty()
            && self
                .break_rules
                .iter()
                .all(|rule| is_safe_structural_token(rule))
            && self.role_markers.iter().all(|marker| {
                is_safe_structural_token(&marker.token) && marker_layer_registered(&marker.layer)
            })
            && self.break_markers.iter().all(|marker| {
                is_safe_structural_token(&marker.token) && marker_layer_registered(&marker.layer)
            })
            && self.decoration_markers.iter().all(|marker| {
                is_safe_structural_token(&marker.token) && marker_layer_registered(&marker.layer)
            })
    }

    /// 该档案是否声明适用于给定包族/版本。空档案对任何宿主都不适用。
    pub fn applies_to(&self, package_family: Option<&str>, package_build: Option<&str>) -> bool {
        self.is_usable()
            && self
                .package_family
                .as_deref()
                .zip(package_family)
                .is_some_and(|(declared, actual)| declared.eq_ignore_ascii_case(actual))
            && self
                .package_build
                .as_deref()
                .zip(package_build)
                .is_some_and(|(declared, actual)| declared == actual)
    }

    /// 档案声明的 UI 变体是否接受帧的 scope root 来源。
    ///
    /// 未声明变体的旧档案只匹配 `None`（旧帧）与 `ComposerAncestor`，
    /// 与 [`RawUiVariant::ChatGpt`] 同一口径；因此旧帧 + 旧档案行为不变。
    pub fn matches_scope_origin(&self, origin: Option<RawScopeRootOrigin>) -> bool {
        if let Some(expected) = self.expected_scope_origin {
            return origin == Some(expected);
        }
        self.ui_variant
            .unwrap_or(RawUiVariant::ChatGpt)
            .matches_scope_origin(origin)
    }

    /// 规则摘要的规范输入：`break_rules` + 角色/边界/装饰标记的**声明顺序**。
    ///
    /// 编码规则（稳定、无歧义）：每条字段先写域标签与 u64 小端长度，再写原文；
    /// 枚举用稳定码（不依赖 serde 变体名），`layer=None` 与 `Some` 分开编码。
    /// 只覆盖规则本身；`profile_id` / 包族 / 样本摘要等元数据不参与，避免同一
    /// 规则因登记信息变化而换摘要。
    pub fn compute_rule_digest(&self) -> String {
        use sha2::Digest;
        fn put(hasher: &mut sha2::Sha256, tag: &[u8], value: &[u8]) {
            hasher.update((tag.len() as u64).to_le_bytes());
            hasher.update(tag);
            hasher.update((value.len() as u64).to_le_bytes());
            hasher.update(value);
        }
        let role_code = |role: ContentRole| match role {
            ContentRole::User => "user",
            ContentRole::Assistant => "assistant",
        };
        let mut hasher = sha2::Sha256::new();
        put(&mut hasher, b"rule_digest_version", b"1");
        for rule in &self.break_rules {
            put(&mut hasher, b"break_rule", rule.as_bytes());
        }
        for marker in &self.role_markers {
            put(
                &mut hasher,
                b"role_attribute",
                marker.attribute.code().as_bytes(),
            );
            put(&mut hasher, b"role_token", marker.token.as_bytes());
            put(
                &mut hasher,
                b"role_value",
                role_code(marker.role).as_bytes(),
            );
            match marker.layer.as_deref() {
                Some(layer) => put(&mut hasher, b"role_layer", layer.as_bytes()),
                None => put(&mut hasher, b"role_layer_absent", b""),
            }
        }
        for marker in &self.break_markers {
            put(
                &mut hasher,
                b"break_attribute",
                marker.attribute.code().as_bytes(),
            );
            put(&mut hasher, b"break_token", marker.token.as_bytes());
            put(&mut hasher, b"break_value", marker.kind.code().as_bytes());
            match marker.layer.as_deref() {
                Some(layer) => put(&mut hasher, b"break_layer", layer.as_bytes()),
                None => put(&mut hasher, b"break_layer_absent", b""),
            }
        }
        for marker in &self.decoration_markers {
            put(
                &mut hasher,
                b"decoration_attribute",
                marker.attribute.code().as_bytes(),
            );
            put(&mut hasher, b"decoration_token", marker.token.as_bytes());
            match marker.layer.as_deref() {
                Some(layer) => put(&mut hasher, b"decoration_layer", layer.as_bytes()),
                None => put(&mut hasher, b"decoration_layer_absent", b""),
            }
        }
        // 双 UI 变体是规则的一部分：同一套标记在两种布局下语义不同。
        // `None` 不写任何字节，旧档案的规则摘要逐字节保持不变（旧样例回归锁死）。
        if let Some(variant) = self.ui_variant {
            put(&mut hasher, b"ui_variant", variant.code().as_bytes());
        }
        // 登记后的拓扑来源同样是规则的一部分；`None` 不写字节，旧档案不变。
        if let Some(origin) = self.expected_scope_origin {
            put(
                &mut hasher,
                b"expected_scope_origin",
                origin.code().as_bytes(),
            );
        }
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// 声明的规则摘要与重算是否一致。`None`（旧样例）返回 `true`，不阻断回放。
    pub fn rule_digest_matches(&self) -> bool {
        self.rule_digest
            .as_deref()
            .is_none_or(|declared| declared == self.compute_rule_digest())
    }
}

/// 两份档案的规则是否等价（内嵌 vs 外部/四帧互比）。
///
/// 显式比较全部规则字段（含 `ui_variant` / `expected_scope_origin`），并以
/// 现算 `compute_rule_digest()` 作为“双方都无摘要”时的兜底；摘要字段本身只在
/// 双方都声明时逐字比较（单边声明是合法的旧样例/规范化差异）。
pub fn profile_rules_match(a: &RawProfileDeclaration, b: &RawProfileDeclaration) -> bool {
    let scope_digest_ok = match (
        a.expected_scope_digest.as_deref(),
        b.expected_scope_digest.as_deref(),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    };
    let rule_digest_ok = match (a.rule_digest.as_deref(), b.rule_digest.as_deref()) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    };
    a.mode == b.mode
        && a.package_family == b.package_family
        && a.package_build == b.package_build
        && a.build_registered == b.build_registered
        && a.replay_version == b.replay_version
        && a.role_markers == b.role_markers
        && a.break_rules == b.break_rules
        && a.break_markers == b.break_markers
        && a.decoration_markers == b.decoration_markers
        && a.ui_variant == b.ui_variant
        && a.expected_scope_origin == b.expected_scope_origin
        && scope_digest_ok
        && rule_digest_ok
        && a.compute_rule_digest() == b.compute_rule_digest()
}

/// 四帧 `scope_root_origin` 是否全部一致（都 `None` 或同一个 `Some`）。
///
/// 混用说明四帧不是同一套 UI 布局（或采集器混入了旧/新帧），整份 bundle 不能
/// 当作同一变体的证据；稳定失败码 `mixed_ui_variant_in_bundle`。
pub fn consistent_scope_root_origin(
    origins: impl IntoIterator<Item = Option<RawScopeRootOrigin>>,
) -> Result<Option<RawScopeRootOrigin>, &'static str> {
    let mut common: Option<Option<RawScopeRootOrigin>> = None;
    for origin in origins {
        match common {
            None => common = Some(origin),
            Some(expected) if expected != origin => {
                return Err("mixed_ui_variant_in_bundle");
            }
            Some(_) => {}
        }
    }
    Ok(common.unwrap_or(None))
}

/// 正式 bundle 的统一来源/档案契约（四个正式入口共用）。
///
/// * 四帧 `scope_root_origin` 必须一致；
/// * 生效档案（外部优先，否则内嵌）必须接受该来源；
/// * `require_strict_codex_origin`：登记/严格验证态下 `Codex` 档案必须锁定
///   `expected_scope_origin == Some(帧来源)`；
/// * 提供外部档案时：`force_embedded_match` 或内嵌档案已声明 → 规则必须等价；
///   外部显式声明的包身份/范围摘要/规则摘要/回放版本必须与采集/重算一致。
pub fn validate_bundle_origin_and_profile_contract(
    bundle: &RawFrameBundle,
    external_profile: Option<&RawProfileDeclaration>,
    force_embedded_match: bool,
    require_strict_codex_origin: bool,
) -> Result<Option<RawScopeRootOrigin>, Vec<&'static str>> {
    let mut errors: Vec<&'static str> = Vec::new();
    let origin = match consistent_scope_root_origin(
        bundle.frames.iter().map(|frame| frame.scope_root_origin),
    ) {
        Ok(origin) => origin,
        Err(code) => {
            errors.push(code);
            return Err(errors);
        }
    };
    let effective = external_profile.unwrap_or(&bundle.profile);
    if !effective.matches_scope_origin(origin) {
        errors.push("ui_variant_mismatch");
    }
    if require_strict_codex_origin
        && effective.ui_variant == Some(RawUiVariant::Codex)
        && (effective.expected_scope_origin.is_none() || effective.expected_scope_origin != origin)
    {
        errors.push("ui_variant_mismatch");
    }
    if let Some(external) = external_profile {
        if (force_embedded_match || profile_is_declared(&bundle.profile))
            && !profile_rules_match(&bundle.profile, external)
        {
            errors.push("embedded_profile_mismatch");
        }
        if let (Some(declared), Some(actual)) = (
            external.expected_scope_digest.as_deref(),
            bundle.capture.scope_binding.as_deref(),
        ) {
            if declared != actual {
                errors.push("profile_scope_binding_mismatch");
            }
        }
        if let (Some(family), Some(actual)) = (
            external.package_family.as_deref(),
            bundle.capture.package_family.as_deref(),
        ) {
            if !family.eq_ignore_ascii_case(actual) {
                errors.push("profile_package_mismatch");
            }
        }
        if let (Some(build), Some(actual)) = (
            external.package_build.as_deref(),
            bundle.capture.package_version.as_deref(),
        ) {
            if build != actual {
                errors.push("profile_package_mismatch");
            }
        }
        if external.rule_digest.as_deref().is_some_and(|digest| {
            !is_safe_sha256_hex(digest) || digest != external.compute_rule_digest()
        }) {
            errors.push("profile_rule_digest_mismatch");
        }
        if external.replay_version != 0 && external.replay_version != RAW_FRAME_VERSION {
            errors.push("profile_replay_version_mismatch");
        }
    }
    // 内嵌档案自己的显式范围声明也必须与 capture 一致；该检查不依赖是否提供
    // 外部档案（--verify-matrix 允许只用内嵌档案）。双方都未声明的旧证据兼容。
    if let (Some(declared), Some(actual)) = (
        bundle.profile.expected_scope_digest.as_deref(),
        bundle.capture.scope_binding.as_deref(),
    ) {
        if declared != actual {
            errors.push("embedded_scope_binding_mismatch");
        }
    }
    if errors.is_empty() {
        Ok(origin)
    } else {
        Err(errors)
    }
}

/// 帧内一个结构节点。id/父 id 是帧内序号，不是 UIA `RuntimeId`。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawStructureNode {
    /// 帧内节点 id（`n0`、`n1`…），只在本帧内有意义。
    pub id: String,
    /// 帧内父节点 id；根为 `None`。
    #[serde(default)]
    pub parent: Option<String>,
    /// 在父节点子序列中的兄弟序号（从 0 起，必须严格递增）。
    pub order: u32,
    /// UIA `ControlType` 数值（`UIA_*ControlTypeId`）。
    pub control_type: u32,
    /// `ClassName` 的安全 token（按空白切分、逐个过滤）；读不到为空。
    #[serde(default)]
    pub class_tokens: Vec<String>,
    /// `AutomationId` 的安全 token；读不到/不安全为 `None`。
    #[serde(default)]
    pub automation_id: Option<String>,
    /// 本节点属性读取状态。
    pub read: RawReadStatus,
    /// 是否 Text 控件。
    #[serde(default)]
    pub is_text_control: bool,
    /// 屏外标记；非 Text 控件为 `None`（未读取 ≠ false）。
    #[serde(default)]
    pub offscreen: Option<bool>,
    /// 正文对齐摘要（12 位小写 hex）；`None` = 无正文/读不到/不可归一化。
    #[serde(default)]
    pub body_digest: Option<String>,
    /// 归一化正文长度（诊断用，不参与证明）。
    #[serde(default)]
    pub body_len: Option<usize>,
    /// 诊断：该 Text 节点**整体**就是角色锚字样（不是正文里出现）。
    #[serde(default)]
    pub text_anchor: Option<TextAnchorKind>,
}

/// 单次正式历史水位读数（脱敏）。夹读的 pre/post 各一份。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawFormalWatermarkRead {
    /// 文件身份（`volume:index` 的安全可比较形式；不含路径）。
    pub file_identity: String,
    /// 文件创建代际。
    pub file_created: u64,
    /// 完整记录数（含 session_meta）。
    pub record_count: u64,
    /// 完整前缀 SHA-256（64 位小写 hex）。
    pub prefix_sha256: String,
    /// 记录边界：读到完整换行记录且自然末尾；false = 不稳定。
    pub record_boundary: bool,
    /// `session_meta.payload.id` 的摘要（12 位小写 hex；不导出真实线程 ID）。
    pub session_meta_digest: String,
}

/// 正式历史的夹读水位：采集前后各读一次，必须完全一致。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawGenerationBracket {
    pub pre: RawFormalWatermarkRead,
    pub post: RawFormalWatermarkRead,
}

/// 帧拍摄时目标线程正式历史的代际（脱敏：只保留可比较形状）。
///
/// 回放要求导出帧与本次历史文件**同代际**：记录数与已观察前缀摘要都必须相等。
/// 缺这份声明 = 旧帧，不能用于对位（historic 版本可能没有该字段）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawFrameGeneration {
    /// 采集时目标别名正式历史的记录数（含 session_meta）。
    pub record_count: u64,
    /// 采集时已观察前缀摘要（12 位小写 hex）。
    pub prefix_digest: String,
    /// 采集前后夹读水位；`None` = 旧帧/未夹读（正式矩阵拒绝）。
    #[serde(default)]
    pub bracket: Option<RawGenerationBracket>,
    /// 同一帧旁路侧（A/B 中非目标那个）的代际与夹读水位。
    /// `None` = 旧帧/旁路缺失或不稳：不能用于签收（正式矩阵拒绝）。
    #[serde(default)]
    pub side: Option<RawFrameSideGeneration>,
}

/// 帧拍摄时旁路侧（A/B 中非目标别名）正式历史的代际（脱敏）。
///
/// 正式帧必须同时证明目标与旁路两侧：目标侧决定本帧对位，旁路侧证明
/// "另一条批准线程在同一采集窗口内没有换代/被改写"。两侧都稳定才允许签收。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawFrameSideGeneration {
    /// 采集时旁路别名正式历史的记录数（含 session_meta）。
    pub record_count: u64,
    /// 采集时旁路别名已观察前缀摘要（12 位小写 hex）。
    pub prefix_digest: String,
    /// 采集前后夹读水位（pre/post 必须一致）。
    pub bracket: RawGenerationBracket,
}

/// 滚动容器的末端观测（旧样例兼容字段）。
///
/// 新导出以 [`RawScrollCandidate`] 为准；本字段只为旧样例/旧读取器保留，回放时
/// 若 `scroll_candidates` 为空，会把它合成为一个 `is_scope_root = true` 的候选。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawScrollObservation {
    /// 帧内滚动容器节点 id。
    pub container_id: String,
    /// 垂直滚动百分比（0..=100 的整数，已取整）；`None` = 不可读。
    #[serde(default)]
    pub vertical_percent: Option<u16>,
    /// 是否到底；由百分比按生产同一阈值（>= 99.5）推出，读不到为 `None`。
    #[serde(default)]
    pub at_end: Option<bool>,
}

/// 单个滚动候选的读取状态。**细粒度**：读不到 ≠ 没有滚动条。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RawScrollReadStatus {
    /// 读到合法百分比（0..=100）。
    Ok,
    /// `ScrollPattern.VerticalScrollPercent == UIA_NoScroll(-1)`：该轴没有滚动。
    NoScroll,
    /// 读到了值但不在 [0,100]（且不是 -1）：不可信。
    OutOfRange,
    /// 节点不提供 `ScrollPattern`。
    PatternUnavailable,
    /// 提供 pattern 但读取 `VerticalScrollPercent` 失败。
    ReadFailed,
}

impl RawScrollReadStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NoScroll => "no_scroll",
            Self::OutOfRange => "out_of_range",
            Self::PatternUnavailable => "pattern_unavailable",
            Self::ReadFailed => "read_failed",
        }
    }
}

/// 一个滚动候选（生产导出与离线回放共用）。
///
/// 唯一权威源是 `is_scope_root && node_id == scope_root_id` 的候选；其余候选
/// （嵌套容器、侧栏先报值等）只作诊断保留，**不得覆盖** scope root。
/// `vertical_percent` 保留 UIA 原始 f64（含 `NoScroll` 的 -1 与越界值），
/// 取整/判定只发生在消费侧。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RawScrollCandidate {
    /// 帧内节点 id。
    pub node_id: String,
    /// 是否采集声明的 scope root。
    #[serde(default)]
    pub is_scope_root: bool,
    /// 该候选的滚动容器是否覆盖所选消息列表（列表 = 候选或位于候选子树内）。
    ///
    /// 这是现行 `inside_list` 的修正口径：列表的**祖先** scope root 为 `true`，
    /// 列表内部嵌套的滚动容器为 `false`。只作诊断，不决定权威源。
    #[serde(default)]
    pub in_list_subtree: bool,
    /// 是否取得 `ScrollPattern`。
    #[serde(default)]
    pub has_scroll_pattern: bool,
    /// `ScrollPattern.CurrentVerticallyScrollable`；读失败按 `false` 记录。
    #[serde(default)]
    pub vertically_scrollable: bool,
    /// UIA 原始垂直百分比；`None` = 读不到/无 pattern。
    #[serde(default)]
    pub vertical_percent: Option<f64>,
    /// 细粒度读取状态。
    pub read_status: RawScrollReadStatus,
}

/// 一次有界原始帧。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RawStructureFrame {
    /// 本机帧别名（如 `f1`），不参与线程身份。
    pub alias: String,
    /// 采样序号（非零才算有采样记录）。
    pub seq: u64,
    /// 验收期望。
    #[serde(default = "default_expectation")]
    pub expectation: RawFrameExpectation,
    /// 本帧应当对位的正式历史别名（A/B）；`None` = 不对位，只报告结构 verdict。
    #[serde(default)]
    pub target_alias: Option<String>,
    /// 采集当时目标别名正式历史的代际（记录数 + 前缀摘要）。回放必须与导出的
    /// 历史同代际；缺失或不符 = 旧帧/换代，拒绝对位。
    #[serde(default)]
    pub formal_generation: Option<RawFrameGeneration>,
    /// 主内容 Document 是否唯一识别。
    pub document_recognized: bool,
    /// composer 子树是否按实例身份恰好排除一次。
    pub composer_excluded: bool,
    /// 枚举是否完整。
    pub enumeration_complete: bool,
    /// 列表直接子节点是否完整枚举（投影时重新判定并复核）。
    #[serde(default)]
    pub list_children_complete: bool,
    /// 节点集合（有界）。
    pub nodes: Vec<RawStructureNode>,
    /// 采集声明的 scope root 节点 id（离线档案的根由采集声明，不重建祖先链）。
    #[serde(default)]
    pub scope_root_id: Option<String>,
    /// scope root 的采集来源（双 UI 变体判别）。
    ///
    /// `None` = 旧帧（未声明；按 ChatGPT 版布局兼容处理，旧行为不变）。
    /// `Some` 时必须与档案的 `ui_variant` 匹配，否则投影不可用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_root_origin: Option<RawScopeRootOrigin>,
    /// 全部滚动候选（含读取失败/NoScroll/OutOfRange），按导出顺序。
    /// 旧样例没有该字段；回放时由 legacy [`RawScrollObservation`] 合成一个。
    #[serde(default)]
    pub scroll_candidates: Vec<RawScrollCandidate>,
    /// 滚动观测（最多一个主滚动容器；旧样例兼容字段）。
    #[serde(default)]
    pub scroll: Option<RawScrollObservation>,
    /// 宿主 PID（0 = 合成样本；正式导出不写真实 PID）。
    #[serde(default)]
    pub host_pid: u32,
    /// 窗口实例代际（0 = 合成样本）。
    #[serde(default)]
    pub window_generation: u64,
    /// 采集时刻（Unix 毫秒）；`None` = 旧样例未记录。
    ///
    /// `Some` 时必须 `> 0`：`<= 0` 是非法值（解析侧拒绝），不得当作"没有时间"。
    #[serde(default)]
    pub captured_at_unix_ms: Option<i64>,
    /// 诊断事实（只允许稳定码/计数，不含正文）。
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

impl RawStructureFrame {
    /// 生效的滚动候选：新字段优先；旧样例由 legacy `scroll` 合成单一
    /// `is_scope_root = true` 候选。**不修改原始帧**。
    pub fn effective_scroll_candidates(&self) -> Vec<RawScrollCandidate> {
        if !self.scroll_candidates.is_empty() {
            return self.scroll_candidates.clone();
        }
        let Some(scroll) = self.scroll.as_ref() else {
            return Vec::new();
        };
        let read_status = if scroll.vertical_percent.is_some() {
            RawScrollReadStatus::Ok
        } else {
            RawScrollReadStatus::ReadFailed
        };
        vec![RawScrollCandidate {
            node_id: scroll.container_id.clone(),
            is_scope_root: true,
            in_list_subtree: false,
            has_scroll_pattern: true,
            vertically_scrollable: scroll.vertical_percent.is_some(),
            vertical_percent: scroll.vertical_percent.map(f64::from),
            read_status,
        }]
    }

    /// scope root 声明：新字段优先，旧样例回退到 legacy 滚动容器。
    pub fn declared_scope_root_id(&self) -> Option<String> {
        self.scope_root_id.clone().or_else(|| {
            self.scroll
                .as_ref()
                .map(|scroll| scroll.container_id.clone())
        })
    }
}

fn default_expectation() -> RawFrameExpectation {
    RawFrameExpectation::Any
}

/// 正式历史一条消息的可见含义。缺省 `Text`（旧样例兼容）。
///
/// `Boundary`/`Uncertain` 必须在导出与回放两侧保留，不能压成普通正文摘要，
/// 否则问答卡/不可判记录会被拼成连续普通问答。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum RawHistoryMessageKind {
    #[default]
    Text,
    Boundary,
    Uncertain,
}

/// 正式历史的一条消息（脱敏）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawHistoryMessage {
    pub role: ContentRole,
    pub digest: String,
    #[serde(default)]
    pub len: Option<usize>,
    #[serde(default)]
    pub kind: RawHistoryMessageKind,
}

/// 正式历史记录的文件代际（脱敏：只保留可比较形状，不含路径/真实 id）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub struct RawFormalGeneration {
    /// 是否取得文件身份/创建代际。
    #[serde(default)]
    pub generation_verified: bool,
    /// 完整记录数（>0 才算有水位）。
    #[serde(default)]
    pub record_count: u64,
    /// 已观察前缀摘要（12 位 hex）；`None` = 无。
    #[serde(default)]
    pub prefix_digest: Option<String>,
    /// 记录边界：该记录是否以完整换行结束且读到自然末尾。
    #[serde(default)]
    pub record_boundary: bool,
}

/// 一条线程的正式历史（按本机别名记录）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawHistoryRecord {
    /// A/B 一类本机别名；真实线程 ID 不导出。
    pub alias: String,
    /// 正式消息的角色/摘要/长度顺序。
    pub messages: Vec<RawHistoryMessage>,
    /// 是否完整读到底。
    pub complete: bool,
    #[serde(default)]
    pub generation: RawFormalGeneration,
}

/// 历史索引/竞争候选的完整度声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub enum RawHistoryIndexCompleteness {
    /// 未声明/旧样例：不能据此排除任何竞争候选。
    #[default]
    Unknown,
    /// 索引遍历完整、所有批准线程都已导出且水位可核。
    Complete,
    /// 已知不完整：可能还有未导出的竞争候选。
    Incomplete,
}

impl RawHistoryIndexCompleteness {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Complete => "complete",
            Self::Incomplete => "incomplete",
        }
    }
}

/// 正式历史索引。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub struct RawHistoryIndex {
    #[serde(default)]
    pub records: Vec<RawHistoryRecord>,
    /// 本应导出但未能核实的竞争候选数；`None` = 未知（按不可核实处理）。
    #[serde(default)]
    pub unverified_competitor_count: Option<u64>,
    /// 索引完整度声明；默认 `Unknown`（旧样例）。
    #[serde(default)]
    pub index_completeness: RawHistoryIndexCompleteness,
    /// 本机批准的别名全集；正式矩阵要求全部在场，缺一即不可排除竞争。
    #[serde(default)]
    pub expected_aliases: Vec<String>,
}

/// 采集身份：包族/版本 + 帧别名/序号。不含窗口标题与进程 ID。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawCaptureIdentity {
    /// 官方包族名；合成样本可省略。
    #[serde(default)]
    pub package_family: Option<String>,
    /// 精确包版本；读不到为 `None`（不得猜邻近版本）。
    #[serde(default)]
    pub package_version: Option<String>,
    /// 采集工具标识（稳定名，不含路径）。
    pub tool: String,
    /// 采集时有序 A/B 批准范围的脱敏绑定摘要（64 位小写 hex）；`None` = 旧样例
    /// 或未绑定。只保存不可逆摘要，不含线程 ID。
    #[serde(default)]
    pub scope_binding: Option<String>,
    /// 采集工具 exe 全字节 sha256（64 位小写 hex）；`None` = 旧样例或读不到。
    /// 用于让冻结 exe 自证采集工具身份，不含路径。
    #[serde(default)]
    pub tool_sha256: Option<String>,
    /// 导出时间（Unix 毫秒，仅诊断排序用）。
    #[serde(default)]
    pub exported_at_unix_ms: i64,
}

/// 正式验收矩阵声明。缺省 = 旧样例/单帧诊断包，**不得用于签收**。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub struct RawAcceptanceMatrix {
    /// 矩阵标识（稳定 token，如 `a-b-a`）。
    #[serde(default)]
    pub matrix_id: Option<String>,
    /// 必须 proven + Matched 的目标别名（至少 A、B）。
    #[serde(default)]
    pub required_proven_targets: Vec<String>,
    /// 必须被结构性/对位性拒绝的目标别名（例如 A 反目标）。
    #[serde(default)]
    pub required_rejected_targets: Vec<String>,
    /// 必须出现一帧“离底或明确缺口”的拒绝。
    #[serde(default)]
    pub require_off_bottom_or_gap_rejection: bool,
}

/// 一个版本化原始帧文件。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RawFrameBundle {
    pub schema: String,
    pub version: u32,
    pub export_status: RawExportStatus,
    pub capture: RawCaptureIdentity,
    #[serde(default)]
    pub profile: RawProfileDeclaration,
    pub frames: Vec<RawStructureFrame>,
    #[serde(default)]
    pub history: RawHistoryIndex,
    /// 正式验收矩阵声明；`None` = 非正式矩阵（旧样例只能作诊断回放）。
    #[serde(default)]
    pub matrix: Option<RawAcceptanceMatrix>,
    /// 导出侧诊断（只允许稳定码）。
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

/// 原始帧解析/校验拒绝原因。每种都给稳定码与可读细节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawFrameRefusal {
    /// 超字节预算（不解析）。
    TooLarge {
        bytes: usize,
        limit: usize,
    },
    /// JSON 语法/类型错误。
    InvalidJson,
    UnknownSchema,
    UnsupportedVersion {
        found: u32,
        expected: u32,
    },
    EmptyFrames,
    TooManyFrames {
        found: usize,
        limit: usize,
    },
    /// 两个物理帧声明了同一别名：矩阵/报告按别名回查会借用另一帧结论。
    DuplicateFrameAlias {
        alias: String,
    },
    NodeBudget {
        frame: String,
        found: usize,
        limit: usize,
    },
    DuplicateNodeId {
        frame: String,
        id: String,
    },
    UnsafeNodeId {
        frame: String,
        id: String,
    },
    BrokenParent {
        frame: String,
        id: String,
    },
    CyclicParent {
        frame: String,
        id: String,
    },
    SiblingOrderBroken {
        frame: String,
        id: String,
    },
    InvalidDigest {
        frame: String,
        id: String,
    },
    InvalidProfile {
        reason: String,
    },
    InvalidAlias {
        alias: String,
    },
    InvalidPackageVersion,
    InvalidCapture {
        reason: String,
    },
    /// 档案声明的规则摘要与重算不一致（规则被改过/绑定错档案）。
    RuleDigestMismatch,
    /// 规则档案的包族/版本与采集身份不一致。
    PackageMismatch,
    /// 外部规则档案没有声明样本摘要域。
    SampleDigestUnbound,
    /// 样本摘要与声明的源文件摘要域不一致。
    SampleDigestMismatch,
    /// 帧内嵌档案与外部待验证档案不一致。
    ProfileMismatch,
    /// 采集身份缺少精确包族/版本（不得猜邻近版本）。
    CapturePackageUnrecorded,
}

impl RawFrameRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooLarge { .. } => "raw_frame_too_large",
            Self::InvalidJson => "raw_frame_invalid_json",
            Self::UnknownSchema => "raw_frame_unknown_schema",
            Self::UnsupportedVersion { .. } => "raw_frame_unsupported_version",
            Self::EmptyFrames => "raw_frame_empty",
            Self::TooManyFrames { .. } => "raw_frame_too_many_frames",
            Self::DuplicateFrameAlias { .. } => "raw_frame_duplicate_alias",
            Self::NodeBudget { .. } => "raw_frame_node_budget",
            Self::DuplicateNodeId { .. } => "raw_frame_duplicate_node",
            Self::UnsafeNodeId { .. } => "raw_frame_unsafe_node_id",
            Self::BrokenParent { .. } => "raw_frame_broken_parent",
            Self::CyclicParent { .. } => "raw_frame_cyclic_parent",
            Self::SiblingOrderBroken { .. } => "raw_frame_sibling_order",
            Self::InvalidDigest { .. } => "raw_frame_invalid_digest",
            Self::InvalidProfile { .. } => "raw_frame_invalid_profile",
            Self::InvalidAlias { .. } => "raw_frame_invalid_alias",
            Self::InvalidPackageVersion => "raw_frame_invalid_package_version",
            Self::InvalidCapture { .. } => "raw_frame_invalid_capture",
            Self::RuleDigestMismatch => "raw_frame_rule_digest_mismatch",
            Self::PackageMismatch => "raw_frame_package_mismatch",
            Self::SampleDigestUnbound => "raw_frame_sample_digest_unbound",
            Self::SampleDigestMismatch => "raw_frame_sample_digest_mismatch",
            Self::ProfileMismatch => "raw_frame_profile_mismatch",
            Self::CapturePackageUnrecorded => "raw_frame_capture_package_unrecorded",
        }
    }

    /// 单行脱敏细节（不含正文）。
    pub fn detail(&self) -> String {
        match self {
            Self::TooLarge { bytes, limit } => format!("bytes={bytes} limit={limit}"),
            Self::UnsupportedVersion { found, expected } => {
                format!("found={found} expected={expected}")
            }
            Self::TooManyFrames { found, limit } => format!("found={found} limit={limit}"),
            Self::DuplicateFrameAlias { alias } => format!("alias={alias}"),
            Self::NodeBudget {
                frame,
                found,
                limit,
            } => format!("frame={frame} found={found} limit={limit}"),
            Self::DuplicateNodeId { frame, id }
            | Self::UnsafeNodeId { frame, id }
            | Self::BrokenParent { frame, id }
            | Self::CyclicParent { frame, id }
            | Self::SiblingOrderBroken { frame, id } => format!("frame={frame} id={id}"),
            Self::InvalidDigest { frame, id } => format!("frame={frame} id={id}"),
            Self::InvalidAlias { alias } => format!("alias={alias}"),
            Self::InvalidProfile { reason } | Self::InvalidCapture { reason } => reason.clone(),
            Self::InvalidJson
            | Self::UnknownSchema
            | Self::EmptyFrames
            | Self::InvalidPackageVersion
            | Self::RuleDigestMismatch
            | Self::PackageMismatch
            | Self::SampleDigestUnbound
            | Self::SampleDigestMismatch
            | Self::ProfileMismatch
            | Self::CapturePackageUnrecorded => String::new(),
        }
    }
}

impl std::fmt::Display for RawFrameRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let detail = self.detail();
        if detail.is_empty() {
            write!(f, "{}", self.code())
        } else {
            write!(f, "{} ({detail})", self.code())
        }
    }
}

/// 解析并校验原始帧文件。**纯函数**：不读文件、不触桌面。
///
/// 校验顺序固定：字节预算 → JSON 语法 → schema → 版本 → 帧数 → 每帧节点预算/
/// 节点 id/父关系/兄弟序号/摘要 → 档案与别名。任何失败都返回稳定码，调用方
/// 不得把"解析失败"当成"语义拒绝"。
pub fn parse_raw_frame_bundle(raw: &str) -> Result<RawFrameBundle, RawFrameRefusal> {
    if raw.len() > MAX_RAW_FRAME_BYTES {
        return Err(RawFrameRefusal::TooLarge {
            bytes: raw.len(),
            limit: MAX_RAW_FRAME_BYTES,
        });
    }
    let bundle: RawFrameBundle =
        serde_json::from_str(raw).map_err(|_| RawFrameRefusal::InvalidJson)?;
    if bundle.schema != RAW_FRAME_SCHEMA {
        return Err(RawFrameRefusal::UnknownSchema);
    }
    if bundle.version != RAW_FRAME_VERSION {
        return Err(RawFrameRefusal::UnsupportedVersion {
            found: bundle.version,
            expected: RAW_FRAME_VERSION,
        });
    }
    if bundle.frames.is_empty() {
        return Err(RawFrameRefusal::EmptyFrames);
    }
    if bundle.frames.len() > MAX_RAW_FRAME_FRAMES {
        return Err(RawFrameRefusal::TooManyFrames {
            found: bundle.frames.len(),
            limit: MAX_RAW_FRAME_FRAMES,
        });
    }
    if let Some(family) = bundle.capture.package_family.as_deref() {
        if !is_safe_structural_token(family) {
            return Err(RawFrameRefusal::InvalidCapture {
                reason: "unsafe_package_family".into(),
            });
        }
    }
    if let Some(version) = bundle.capture.package_version.as_deref() {
        if !is_safe_package_version(version) {
            return Err(RawFrameRefusal::InvalidPackageVersion);
        }
    }
    // 范围绑定/工具身份只接受完整 sha256 形状；旧样例缺字段（None）仍可诊断。
    for (field, value) in [
        ("scope_binding", bundle.capture.scope_binding.as_deref()),
        ("tool_sha256", bundle.capture.tool_sha256.as_deref()),
    ] {
        if let Some(value) = value {
            if !is_safe_sha256_hex(value) {
                return Err(RawFrameRefusal::InvalidCapture {
                    reason: format!("invalid_{field}"),
                });
            }
        }
    }
    // 内嵌档案与采集身份的包族/精确版本必须一致；规则摘要（若声明）已重算。
    // 源文件摘要域的外绑定只在外部 `--profile` 路径强制：内嵌档案若声明该域
    // 会形成"摘要包含自身"的自指，交由回放侧按 legacy 诊断处理。
    bind_profile_to_capture(&bundle.capture, &bundle.profile, false, None)?;
    if let Some(matrix) = bundle.matrix.as_ref() {
        validate_acceptance_matrix(matrix)?;
    }
    for record in &bundle.history.records {
        if !is_safe_frame_alias(&record.alias) {
            return Err(RawFrameRefusal::InvalidAlias {
                alias: record.alias.clone(),
            });
        }
        for message in &record.messages {
            if !is_safe_digest_hex(&message.digest) {
                return Err(RawFrameRefusal::InvalidDigest {
                    frame: record.alias.clone(),
                    id: "history".into(),
                });
            }
        }
        if let Some(digest) = record.generation.prefix_digest.as_deref() {
            if !is_safe_digest_hex(digest) {
                return Err(RawFrameRefusal::InvalidDigest {
                    frame: record.alias.clone(),
                    id: "generation".into(),
                });
            }
        }
    }
    for alias in &bundle.history.expected_aliases {
        if !is_safe_frame_alias(alias) {
            return Err(RawFrameRefusal::InvalidAlias {
                alias: alias.clone(),
            });
        }
    }
    let mut frame_aliases: std::collections::BTreeSet<&str> = Default::default();
    for frame in &bundle.frames {
        if !is_safe_frame_alias(&frame.alias) {
            return Err(RawFrameRefusal::InvalidAlias {
                alias: frame.alias.clone(),
            });
        }
        // 帧别名是物理帧的身份：重复会让"按别名回查"把另一帧的结论当成
        // 本帧结论（第 3 物理帧借用第 1 帧），必须在解析层直接拒绝。
        if !frame_aliases.insert(frame.alias.as_str()) {
            return Err(RawFrameRefusal::DuplicateFrameAlias {
                alias: frame.alias.clone(),
            });
        }
        if let Some(target_alias) = frame.target_alias.as_deref() {
            if !is_safe_frame_alias(target_alias) {
                return Err(RawFrameRefusal::InvalidAlias {
                    alias: target_alias.to_string(),
                });
            }
        }
        // 采集时刻：缺省（None）= 旧样例；Some 必须为正 Unix 毫秒。
        if frame
            .captured_at_unix_ms
            .is_some_and(|captured_at| captured_at <= 0)
        {
            return Err(RawFrameRefusal::InvalidCapture {
                reason: format!("frame={} invalid_captured_at_unix_ms", frame.alias),
            });
        }
        if let Some(generation) = frame.formal_generation.as_ref() {
            if !is_safe_digest_hex(&generation.prefix_digest) {
                return Err(RawFrameRefusal::InvalidDigest {
                    frame: frame.alias.clone(),
                    id: "frame_generation".into(),
                });
            }
            if let Some(bracket) = generation.bracket.as_ref() {
                if !bracket_reads_well_formed(bracket) {
                    return Err(RawFrameRefusal::InvalidDigest {
                        frame: frame.alias.clone(),
                        id: "frame_bracket".into(),
                    });
                }
            }
            if let Some(side) = generation.side.as_ref() {
                if !is_safe_digest_hex(&side.prefix_digest) {
                    return Err(RawFrameRefusal::InvalidDigest {
                        frame: frame.alias.clone(),
                        id: "frame_side_generation".into(),
                    });
                }
                if !bracket_reads_well_formed(&side.bracket) {
                    return Err(RawFrameRefusal::InvalidDigest {
                        frame: frame.alias.clone(),
                        id: "frame_side_bracket".into(),
                    });
                }
            }
        }
        if frame.nodes.len() > MAX_RAW_FRAME_NODES {
            return Err(RawFrameRefusal::NodeBudget {
                frame: frame.alias.clone(),
                found: frame.nodes.len(),
                limit: MAX_RAW_FRAME_NODES,
            });
        }
        let mut ids = std::collections::BTreeMap::new();
        for (position, node) in frame.nodes.iter().enumerate() {
            if !is_safe_frame_alias(&node.id) {
                return Err(RawFrameRefusal::UnsafeNodeId {
                    frame: frame.alias.clone(),
                    id: node.id.clone(),
                });
            }
            if ids.insert(node.id.as_str(), position).is_some() {
                return Err(RawFrameRefusal::DuplicateNodeId {
                    frame: frame.alias.clone(),
                    id: node.id.clone(),
                });
            }
            if let Some(digest) = node.body_digest.as_deref() {
                if !is_safe_digest_hex(digest) {
                    return Err(RawFrameRefusal::InvalidDigest {
                        frame: frame.alias.clone(),
                        id: node.id.clone(),
                    });
                }
            }
            for token in node
                .class_tokens
                .iter()
                .map(String::as_str)
                .chain(node.automation_id.as_deref())
            {
                if !is_safe_structural_token(token) {
                    return Err(RawFrameRefusal::UnsafeNodeId {
                        frame: frame.alias.clone(),
                        id: node.id.clone(),
                    });
                }
            }
        }
        // 父必须存在、层次无环；兄弟序号在各自父下严格递增。
        for node in &frame.nodes {
            let mut cursor = node.parent.as_deref();
            let mut hops = 0usize;
            while let Some(parent_id) = cursor {
                let Some(parent) = ids.get(parent_id) else {
                    return Err(RawFrameRefusal::BrokenParent {
                        frame: frame.alias.clone(),
                        id: node.id.clone(),
                    });
                };
                hops += 1;
                if hops > frame.nodes.len() {
                    return Err(RawFrameRefusal::CyclicParent {
                        frame: frame.alias.clone(),
                        id: node.id.clone(),
                    });
                }
                cursor = frame.nodes[*parent].parent.as_deref();
            }
        }
        let mut previous: std::collections::BTreeMap<Option<&str>, u32> = Default::default();
        for node in &frame.nodes {
            if let Some(previous_order) = previous.insert(node.parent.as_deref(), node.order) {
                if node.order <= previous_order {
                    return Err(RawFrameRefusal::SiblingOrderBroken {
                        frame: frame.alias.clone(),
                        id: node.id.clone(),
                    });
                }
            }
        }
        if let Some(scroll) = frame.scroll.as_ref() {
            if !ids.contains_key(scroll.container_id.as_str()) {
                return Err(RawFrameRefusal::BrokenParent {
                    frame: frame.alias.clone(),
                    id: scroll.container_id.clone(),
                });
            }
            if scroll.vertical_percent.is_some_and(|percent| percent > 100) {
                return Err(RawFrameRefusal::InvalidCapture {
                    reason: "invalid_scroll_percent".into(),
                });
            }
        }
        if let Some(scope_root_id) = frame.scope_root_id.as_deref() {
            if !is_safe_frame_alias(scope_root_id) {
                return Err(RawFrameRefusal::UnsafeNodeId {
                    frame: frame.alias.clone(),
                    id: scope_root_id.to_string(),
                });
            }
            if !ids.contains_key(scope_root_id) {
                return Err(RawFrameRefusal::BrokenParent {
                    frame: frame.alias.clone(),
                    id: scope_root_id.to_string(),
                });
            }
        }
        for candidate in &frame.scroll_candidates {
            if !is_safe_frame_alias(&candidate.node_id) {
                return Err(RawFrameRefusal::UnsafeNodeId {
                    frame: frame.alias.clone(),
                    id: candidate.node_id.clone(),
                });
            }
            if !ids.contains_key(candidate.node_id.as_str()) {
                return Err(RawFrameRefusal::BrokenParent {
                    frame: frame.alias.clone(),
                    id: candidate.node_id.clone(),
                });
            }
            if candidate
                .vertical_percent
                .is_some_and(|percent| !percent.is_finite())
            {
                return Err(RawFrameRefusal::InvalidCapture {
                    reason: "invalid_scroll_candidate_percent".into(),
                });
            }
        }
    }
    Ok(bundle)
}

/// 投影诊断：让"为什么判不出来"成为可复核事实，而不是一句错误。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RawProjectionDiagnostics {
    /// 选中的消息列表容器 id。
    pub list_container_id: Option<String>,
    /// 列表直接子节点总数。
    pub direct_children: usize,
    /// 每个直接子节点的分类摘要（顺序同兄弟链）。
    pub children: Vec<(String, ListChildKind)>,
    /// 证据不足/结构未知的原因码。
    pub reasons: Vec<&'static str>,
    /// 结构标记发现（仅候选，不自动登记）。
    pub marker_candidates: Vec<RawMarkerCandidate>,
    /// 本帧认定的 scope root（声明或旧样例回退）。
    pub scope_root_id: Option<String>,
    /// 全部滚动候选（保留导出顺序；`in_list_subtree` 按本帧选中列表重算）。
    pub scroll_candidates: Vec<RawScrollCandidate>,
    /// 帧自带诊断（采集侧稳定码；回放只透传，不参与判据）。
    pub frame_diagnostics: Vec<String>,
}

/// 从原始帧节点事实里发现的结构标记候选。
///
/// 只有一个 token 在**至少两条**正文容器上出现、且这些容器的正文锚候选角色
/// **完全一致**、并且两种角色都各有一个候选时，才作为"有证据的候选"报告。
/// 候选永远不自动登记为生产档案（合成档案只在测试注入）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawMarkerCandidate {
    pub attribute: RawMarkerAttribute,
    pub token: String,
    /// 依据正文锚候选推断的角色（**不是**证明）。
    pub provisional_role: ContentRole,
    /// 出现的正文容器数。
    pub occurrences: usize,
    /// 出现该 token 的正文容器总数（含角色未知项）。
    pub message_children: usize,
    /// 与 provisional_role 冲突的容器数；必须为 0 才算候选。
    pub conflicts: usize,
}

impl RawMarkerCandidate {
    pub fn code(&self) -> &'static str {
        match self.attribute {
            RawMarkerAttribute::AutomationId => "marker_candidate_automation_id",
            RawMarkerAttribute::ClassToken => "marker_candidate_class_token",
        }
    }
}

fn node_has_class_token(node: &RawStructureNode, token: &str) -> bool {
    node.class_tokens.iter().any(|candidate| candidate == token)
}

fn node_matches_marker(
    node: &RawStructureNode,
    attribute: RawMarkerAttribute,
    token: &str,
) -> bool {
    match attribute {
        RawMarkerAttribute::AutomationId => node.automation_id.as_deref() == Some(token),
        RawMarkerAttribute::ClassToken => node_has_class_token(node, token),
    }
}

/// 节点子树（含自身）里是否有可读正文。
fn subtree_has_body(nodes: &[RawStructureNode], index: usize) -> bool {
    let id = nodes[index].id.as_str();
    nodes
        .iter()
        .enumerate()
        .any(|(other, node)| node.body_digest.is_some() && node_is_in_subtree(nodes, other, id))
}

/// `candidate` 是否位于 `ancestor_id` 的子树内（含自身）。
fn node_is_in_subtree(nodes: &[RawStructureNode], candidate: usize, ancestor_id: &str) -> bool {
    let mut cursor = Some(nodes[candidate].id.as_str());
    let mut hops = 0usize;
    while let Some(id) = cursor {
        if id == ancestor_id {
            return true;
        }
        hops += 1;
        if hops > nodes.len() {
            return false;
        }
        cursor = nodes
            .iter()
            .find(|node| node.id == id)
            .and_then(|node| node.parent.as_deref());
    }
    false
}

/// 生产导出诊断用：`candidate` 是否位于 `ancestor_id` 子树内（含自身）。
pub fn raw_node_is_in_subtree(
    nodes: &[RawStructureNode],
    candidate: usize,
    ancestor_id: &str,
) -> bool {
    node_is_in_subtree(nodes, candidate, ancestor_id)
}

/// 共享消息列表选择用的**统一节点视图**。离线 `RawStructureNode` 与 Windows
/// 实时 `StructureNode` 都先映射成这个视图，再调用 [`select_message_list`]，
/// 保证生产与回放是同一套选择规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageListNodeFacts<'a> {
    /// 帧内/本帧内节点 id。
    pub node_id: &'a str,
    /// 父节点 id；根为 `None`。
    pub parent_id: Option<&'a str>,
    /// 节点**自身**（不含子树）是否携带非空正文。
    pub has_non_empty_body: bool,
}

/// 消息列表选择结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageListSelection {
    /// 唯一选中：列表 id、相对 scope root 的深度、直接正文子节点数。
    Selected {
        list_id: String,
        depth: usize,
        body_children: usize,
    },
    /// scope root 子树内没有候选。
    Absent,
    /// 最小深度上并列多个候选：拒绝猜测。
    Ambiguous { depth: usize, candidates: usize },
}

/// 共享的消息列表选择（生产与回放**唯一**实现）。
///
/// 规则（architect 裁决 2026-12-04）：
/// * 只在 `scope_root_id` 子树内找候选（scope root 自身也算候选，depth = 0）；
/// * 候选 = **直接子节点**中"子树含非空正文"的数量 >= 2 的节点；
/// * 取相对 scope root 的 depth 最小者；
/// * 同最小 depth 并列 → [`MessageListSelection::Ambiguous`]，禁止用直接子节点
///   数最多、displayLabel、样本名或交替次序破平。
///
/// 纯函数：不读文件、不触桌面、不修改输入。
pub fn select_message_list(
    scope_root_id: &str,
    nodes: &[MessageListNodeFacts<'_>],
) -> MessageListSelection {
    use std::collections::BTreeMap;
    let Some(root_index) = nodes.iter().position(|node| node.node_id == scope_root_id) else {
        return MessageListSelection::Absent;
    };
    let index_of: BTreeMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(index, node)| (node.node_id, index))
        .collect();

    // scope root 子树内的节点与相对深度（父链必须回到 scope root）。
    let mut in_scope = vec![false; nodes.len()];
    let mut depth = vec![0usize; nodes.len()];
    for (index, _) in nodes.iter().enumerate() {
        let mut cursor = Some(index);
        let mut hops = 0usize;
        let mut reached_root = false;
        while let Some(current) = cursor {
            if current == root_index {
                reached_root = true;
                break;
            }
            hops += 1;
            if hops > nodes.len() {
                break;
            }
            cursor = nodes[current]
                .parent_id
                .and_then(|parent| index_of.get(parent).copied());
        }
        if reached_root {
            in_scope[index] = true;
            depth[index] = hops;
        }
    }
    if !in_scope[root_index] {
        return MessageListSelection::Absent;
    }

    // scope 内父子链（父节点也必须在 scope 内）。
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (index, node) in nodes.iter().enumerate() {
        if !in_scope[index] || index == root_index {
            continue;
        }
        let Some(parent) = node
            .parent_id
            .and_then(|parent| index_of.get(parent).copied())
        else {
            continue;
        };
        if in_scope[parent] {
            children[parent].push(index);
        }
    }

    // 子树正文：先取自身事实，再按深度从深到浅向父节点传播。
    let mut subtree_body: Vec<bool> = nodes.iter().map(|node| node.has_non_empty_body).collect();
    let mut by_depth: Vec<usize> = (0..nodes.len()).filter(|index| in_scope[*index]).collect();
    by_depth.sort_by_key(|index| std::cmp::Reverse(depth[*index]));
    for index in by_depth {
        if !subtree_body[index] {
            continue;
        }
        if index == root_index {
            continue;
        }
        if let Some(parent) = nodes[index]
            .parent_id
            .and_then(|parent| index_of.get(parent).copied())
        {
            if in_scope[parent] {
                subtree_body[parent] = true;
            }
        }
    }

    // 候选：直接正文子树 >= 2；取最小 depth，同 depth 并列即歧义。
    let mut best_depth: Option<usize> = None;
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for index in (0..nodes.len()).filter(|index| in_scope[*index]) {
        let body_children = children[index]
            .iter()
            .filter(|child| subtree_body[**child])
            .count();
        if body_children < 2 {
            continue;
        }
        match best_depth {
            None => {
                best_depth = Some(depth[index]);
                candidates = vec![(index, body_children)];
            }
            Some(best) if depth[index] < best => {
                best_depth = Some(depth[index]);
                candidates = vec![(index, body_children)];
            }
            Some(best) if depth[index] == best => candidates.push((index, body_children)),
            Some(_) => {}
        }
    }
    let Some(best_depth) = best_depth else {
        return MessageListSelection::Absent;
    };
    if candidates.len() > 1 {
        return MessageListSelection::Ambiguous {
            depth: best_depth,
            candidates: candidates.len(),
        };
    }
    let (index, body_children) = candidates[0];
    MessageListSelection::Selected {
        list_id: nodes[index].node_id.to_string(),
        depth: best_depth,
        body_children,
    }
}

/// 节点子树（含自身）里的正文锚候选。多个不同锚 → `None`（不确定）。
fn subtree_text_anchor(nodes: &[RawStructureNode], index: usize) -> Option<TextAnchorKind> {
    let id = nodes[index].id.as_str();
    let mut found: Option<TextAnchorKind> = None;
    for (other, node) in nodes.iter().enumerate() {
        let Some(anchor) = node.text_anchor else {
            continue;
        };
        if !node_is_in_subtree(nodes, other, id) {
            continue;
        }
        match found {
            None => found = Some(anchor),
            Some(existing) if existing == anchor => {}
            Some(_) => return None,
        }
    }
    found
}

/// 节点子树（含自身）的正文摘要（顺序拼接后的单一摘要）与长度。
///
/// 生产观测按容器内 Text 顺序拼接后算一个摘要；这里用"子树内按文档顺序的第一个
/// 带摘要节点 + 其余长度"无法等价，因此原始帧按**每个容器**保留它自己的合并
/// 摘要（导出侧已合并）。投影只读该容器直接对应的摘要，不回退拼子树。
fn container_body(node: &RawStructureNode) -> (Option<String>, usize) {
    (node.body_digest.clone(), node.body_len.unwrap_or(0))
}

/// 解析本帧唯一权威滚动源（scope root 自身）。
///
/// 返回 `(scroll_at_end, 全部候选, 稳定诊断)`：
/// * 只有 `is_scope_root && node_id == scope_root_id` 的候选能给出结论；
/// * 多个 scope-root 候选（或声明不一致）→ `scroll_scope_ambiguous`；
/// * 读取状态非 `Ok` → `None` + 对应稳定码，绝不回退到任何子候选/最低候选；
/// * 其余候选全部保留（`in_list_subtree` 按本帧选中列表重算）。
/// * 嵌套候选报到底而 scope root 不可读/未到底时，追加诊断
///   `scroll_nested_diverged`（仅诊断，不影响结论）。
fn resolve_scope_scroll(
    frame: &RawStructureFrame,
    scope_root_id: &str,
    list_index: usize,
) -> (Option<bool>, Vec<RawScrollCandidate>, Vec<&'static str>) {
    let mut reasons: Vec<&'static str> = Vec::new();
    let mut candidates = frame.effective_scroll_candidates();
    for candidate in candidates.iter_mut() {
        // 修正口径：列表是否位于该候选的滚动子树内（候选覆盖列表）。
        candidate.in_list_subtree =
            node_is_in_subtree(&frame.nodes, list_index, &candidate.node_id);
    }

    let root_candidates: Vec<&RawScrollCandidate> =
        candidates.iter().filter(|c| c.is_scope_root).collect();
    let conflicting = root_candidates.len() > 1
        || root_candidates
            .iter()
            .any(|candidate| candidate.node_id != scope_root_id);

    let mut scroll_at_end: Option<bool> = None;
    if conflicting {
        reasons.push("scroll_scope_ambiguous");
    } else if let Some(candidate) = root_candidates.first() {
        match candidate.read_status {
            RawScrollReadStatus::Ok if !candidate.has_scroll_pattern => {
                reasons.push("scroll_scope_pattern_missing")
            }
            RawScrollReadStatus::Ok if !candidate.vertically_scrollable => {
                reasons.push("scope_root_not_scrollable")
            }
            RawScrollReadStatus::Ok => match candidate.vertical_percent {
                Some(percent) => scroll_at_end = Some(percent >= 99.5),
                None => reasons.push("scroll_scope_read_failed"),
            },
            RawScrollReadStatus::NoScroll => reasons.push("scroll_scope_no_scroll"),
            RawScrollReadStatus::OutOfRange => reasons.push("scroll_scope_out_of_range"),
            RawScrollReadStatus::PatternUnavailable => reasons.push("scroll_scope_pattern_missing"),
            RawScrollReadStatus::ReadFailed => reasons.push("scroll_scope_read_failed"),
        }
    } else {
        // 声明了 scope root，却没有任何候选为其读出 pattern/值。
        reasons.push("scroll_scope_pattern_missing");
    }

    // 嵌套候选与 scope root 的底边不一致：只作诊断，证明嵌套值不得覆盖权威源。
    let nested_diverged = candidates.iter().filter(|c| !c.is_scope_root).any(|c| {
        if c.read_status != RawScrollReadStatus::Ok || !c.has_scroll_pattern {
            return false;
        }
        let Some(percent) = c.vertical_percent else {
            return false;
        };
        let nested_at_end = percent >= 99.5;
        match scroll_at_end {
            Some(root_at_end) => root_at_end != nested_at_end,
            None => true,
        }
    });
    if nested_diverged {
        reasons.push("scroll_nested_diverged");
    }
    (scroll_at_end, candidates, reasons)
}

/// 用给定档案把一帧原始节点事实投影成生产同款 `ContentTailObservation`。
///
/// 顺序（与任务 2 反例纪律一致）：
/// 1. 先保留列表**全部直接子节点**的结构与顺序；
/// 2. 再逐项分类：已证消息 / 已证装饰 / 卡片或工具边界 / 缺口 / 未知；
/// 3. 只有已证装饰允许在尾段内被跳过；其余非消息项一律造成缺口；
/// 4. 底部由完整兄弟链（末项之后无未知/缺口/消息）+ 滚动末端观测 + 采样序号
///    共同给出；视口上方的屏外旧消息不否决实际完整的最新尾段。
pub fn project_raw_frame(
    frame: &RawStructureFrame,
    profile: &RawProfileDeclaration,
) -> (ContentTailObservation, RawProjectionDiagnostics) {
    let mut diagnostics = RawProjectionDiagnostics::default();
    let mut observation = ContentTailObservation {
        document_recognized: frame.document_recognized,
        list_container_id: None,
        list_children_complete: frame.list_children_complete,
        containers: Vec::new(),
        gap: if frame.enumeration_complete {
            ContentGapState::Clean
        } else {
            ContentGapState::Incomplete
        },
        boundary: TailBoundaryObservation {
            last_container_is_last_child: false,
            scroll_at_end: None,
            messages_below_viewport: 0,
        },
        composer_excluded: frame.composer_excluded,
        enumeration_complete: frame.enumeration_complete,
        host_pid: frame.host_pid,
        window_generation: frame.window_generation,
        sample_seq: frame.seq,
    };
    // 双 UI 变体门禁：档案的 `ui_variant` 必须接受本帧声明的 scope root 来源。
    // 旧帧（None）+ 旧档案（None）命中 `ChatGpt` 兼容口径，后续判据逐项不变；
    // 不匹配的帧不给任何容器结论（空 containers + 未知边界），只留稳定诊断码。
    if !profile.matches_scope_origin(frame.scope_root_origin) {
        diagnostics.reasons.push("ui_variant_mismatch");
        return (observation, diagnostics);
    }
    if !frame.document_recognized || !frame.composer_excluded {
        diagnostics.reasons.push("document_or_composer_unproven");
        return (observation, diagnostics);
    }
    if frame.nodes.is_empty() {
        diagnostics.reasons.push("empty_node_set");
        return (observation, diagnostics);
    }
    if !profile.role_markers.is_empty() && !profile.is_usable() {
        diagnostics.reasons.push("profile_not_usable");
        return (observation, diagnostics);
    }
    // 规则摘要：有声明但重算不一致 → 直接拒绝（parser 已挡文件；这里防绕过）。
    if !profile.rule_digest_matches() {
        diagnostics.reasons.push("raw_frame_rule_digest_mismatch");
        return (observation, diagnostics);
    }
    if profile.rule_digest.is_none()
        && (!profile.role_markers.is_empty()
            || !profile.break_markers.is_empty()
            || !profile.decoration_markers.is_empty()
            || !profile.break_rules.is_empty())
    {
        // 旧样例：只诊断，不阻断。
        diagnostics.reasons.push("profile_rule_digest_absent");
    }
    diagnostics.frame_diagnostics = frame.diagnostics.clone();

    // scope root：新字段优先，旧样例回退到 legacy 滚动容器；再回退到唯一
    // `is_scope_root` 候选（仍是采集声明，不从祖先链重建）。多个不同候选 → 歧义。
    let resolved_scope_root = match frame.declared_scope_root_id() {
        Some(id) => Some(id),
        None => {
            let candidates = frame.effective_scroll_candidates();
            let mut roots: std::collections::BTreeSet<&str> = candidates
                .iter()
                .filter(|candidate| candidate.is_scope_root)
                .map(|candidate| candidate.node_id.as_str())
                .collect();
            match roots.len() {
                0 => None,
                1 => roots.pop_first().map(str::to_string),
                _ => {
                    diagnostics.reasons.push("scope_root_ambiguous");
                    return (observation, diagnostics);
                }
            }
        }
    };
    let Some(scope_root_id) = resolved_scope_root else {
        diagnostics.reasons.push("scope_root_missing");
        return (observation, diagnostics);
    };
    if !frame.nodes.iter().any(|node| node.id == scope_root_id) {
        diagnostics.reasons.push("scope_root_missing");
        return (observation, diagnostics);
    }
    diagnostics.scope_root_id = Some(scope_root_id.clone());

    // 每个节点的直接子节点（按兄弟序号排序）。
    let mut ordered_children: Vec<Vec<usize>> = vec![Vec::new(); frame.nodes.len()];
    for (index, node) in frame.nodes.iter().enumerate() {
        if let Some(parent_id) = node.parent.as_deref() {
            if let Some(parent) = frame.nodes.iter().position(|n| n.id == parent_id) {
                ordered_children[parent].push(index);
            }
        }
    }
    for children in ordered_children.iter_mut() {
        children.sort_by_key(|index| frame.nodes[*index].order);
    }

    // 消息列表：生产与回放共用同一个纯函数（depth 最小者；同 depth 并列拒绝）。
    let facts: Vec<MessageListNodeFacts<'_>> = frame
        .nodes
        .iter()
        .map(|node| MessageListNodeFacts {
            node_id: node.id.as_str(),
            parent_id: node.parent.as_deref(),
            has_non_empty_body: node.body_digest.is_some()
                || node.body_len.is_some_and(|len| len > 0),
        })
        .collect();
    let list_index = match select_message_list(&scope_root_id, &facts) {
        MessageListSelection::Selected { list_id, .. } => frame
            .nodes
            .iter()
            .position(|node| node.id == list_id)
            .expect("select_message_list 只返回帧内节点"),
        MessageListSelection::Absent => {
            diagnostics.reasons.push("list_absent");
            return (observation, diagnostics);
        }
        MessageListSelection::Ambiguous { .. } => {
            diagnostics.reasons.push("list_ambiguous");
            return (observation, diagnostics);
        }
    };
    let list_id = frame.nodes[list_index].id.clone();
    observation.list_container_id = Some(list_id.clone());
    diagnostics.list_container_id = Some(list_id.clone());
    let children = ordered_children[list_index].clone();
    diagnostics.direct_children = children.len();

    let mut last_message_position: Option<usize> = None;
    let mut last_on_screen_message_position: Option<usize> = None;
    let mut has_non_message_child = false;
    for (position, child_index) in children.iter().enumerate() {
        let node = &frame.nodes[*child_index];
        let has_body = subtree_has_body(&frame.nodes, *child_index);
        let read_failed = matches!(node.read, RawReadStatus::Failed);
        let role = profile
            .role_markers
            .iter()
            .filter(|marker| marker_layer_at_list_child(&marker.layer))
            .find(|marker| node_matches_marker(node, marker.attribute, &marker.token))
            .map(|marker| marker.role);
        let break_kind = profile
            .break_markers
            .iter()
            .filter(|marker| marker_layer_at_list_child(&marker.layer))
            .find(|marker| node_matches_marker(node, marker.attribute, &marker.token))
            .map(|marker| marker.kind);
        let decoration = profile
            .decoration_markers
            .iter()
            .filter(|marker| marker_layer_at_list_child(&marker.layer))
            .any(|marker| node_matches_marker(node, marker.attribute, &marker.token));
        let text_anchor = subtree_text_anchor(&frame.nodes, *child_index);

        // 分类顺序：边界标记 → 装饰标记 → 角色标记（消息）→ 缺口 → 未知。
        let kind = if let Some(kind) = break_kind {
            kind.as_list_child_kind()
        } else if decoration {
            ListChildKind::Decoration
        } else if role.is_some() {
            if container_body(node).0.is_none() || read_failed {
                // 已证消息容器但取不到合并正文：这是缺口，不是消息。
                ListChildKind::Gap
            } else {
                ListChildKind::Message
            }
        } else if read_failed || !has_body {
            ListChildKind::Gap
        } else {
            ListChildKind::Unknown
        };
        let role_source = if role.is_some() {
            RoleEvidenceSource::StructuralControl
        } else if matches!(kind, ListChildKind::Unknown) && text_anchor.is_some() {
            // 正文锚是唯一角色线索：显式标记为被禁止的证据来源，分类器直接拒绝。
            RoleEvidenceSource::TextAnchorOnly
        } else {
            RoleEvidenceSource::Unavailable
        };
        if kind == ListChildKind::Message {
            last_message_position = Some(position);
            if node.offscreen != Some(true) {
                last_on_screen_message_position = Some(position);
            }
        }
        if !matches!(kind, ListChildKind::Message | ListChildKind::Decoration) {
            has_non_message_child = true;
        }
        let (body_digest, body_len) = container_body(node);
        diagnostics.children.push((node.id.clone(), kind));
        observation.containers.push(MessageContainerObservation {
            container_id: node.id.clone(),
            parent_id: Some(list_id.clone()),
            order: node.order,
            kind,
            role,
            role_source,
            body_digest_hex: body_digest,
            body_len,
            offscreen: node.offscreen.unwrap_or(false),
            text_complete: !read_failed,
            text_anchor,
        });
    }
    // 尾部判定：最后一条消息之后的直接子节点只能是已证装饰。
    observation.boundary.last_container_is_last_child = last_message_position.is_some_and(|last| {
        children.iter().skip(last + 1).all(|index| {
            let node = &frame.nodes[*index];
            profile
                .decoration_markers
                .iter()
                .filter(|marker| marker_layer_at_list_child(&marker.layer))
                .any(|marker| node_matches_marker(node, marker.attribute, &marker.token))
        })
    });
    // 视口**下方**仍可能有未读消息：最后一条在屏消息之后的所有子节点都不是
    // "已证装饰"时，不能声称已到达列表底部（交给分类器按缺口/非尾部拒绝）。
    observation.boundary.messages_below_viewport = match last_on_screen_message_position {
        Some(last_on_screen) => children
            .iter()
            .skip(last_on_screen + 1)
            .filter(|index| {
                let node = &frame.nodes[**index];
                node.offscreen == Some(true)
                    || !profile
                        .decoration_markers
                        .iter()
                        .filter(|marker| marker_layer_at_list_child(&marker.layer))
                        .any(|marker| node_matches_marker(node, marker.attribute, &marker.token))
            })
            .count(),
        None => 0,
    };
    if has_non_message_child {
        // 未分类/缺口/卡片/工具出现在列表里：分类器按 MidGap 拒绝。
        observation.gap = ContentGapState::Unclassified;
        diagnostics.reasons.push("unclassified_or_gap_in_tail");
    }
    let (scroll_at_end, scroll_candidates, scroll_reasons) =
        resolve_scope_scroll(frame, &scope_root_id, list_index);
    observation.boundary.scroll_at_end = scroll_at_end;
    diagnostics.scroll_candidates = scroll_candidates;
    let had_scroll_reason = !scroll_reasons.is_empty();
    diagnostics.reasons.extend(scroll_reasons);
    if observation.boundary.scroll_at_end.is_none() && !had_scroll_reason {
        diagnostics.reasons.push("scroll_end_unreadable");
    }
    if !profile.is_usable() {
        diagnostics.reasons.push("profile_empty_or_unregistered");
    }
    diagnostics.marker_candidates = discover_marker_candidates(frame, &children, &frame.nodes);
    (observation, diagnostics)
}

/// 从一帧的列表直接子节点里发现结构标记候选（有证据才报告）。
fn discover_marker_candidates(
    _frame: &RawStructureFrame,
    children: &[usize],
    nodes: &[RawStructureNode],
) -> Vec<RawMarkerCandidate> {
    use std::collections::BTreeMap;
    // token → (角色 → 出现数, 冲突数)
    let mut candidates: BTreeMap<(RawMarkerAttribute, String), (usize, usize, usize, usize)> =
        BTreeMap::new();
    let mut message_children = 0usize;
    for child in children {
        let (digest, _) = container_body(&nodes[*child]);
        if digest.is_none() {
            continue;
        }
        message_children += 1;
        let anchor = subtree_text_anchor(nodes, *child);
        for (attribute, token) in nodes[*child]
            .class_tokens
            .iter()
            .map(|token| (RawMarkerAttribute::ClassToken, token.clone()))
            .chain(
                nodes[*child]
                    .automation_id
                    .as_deref()
                    .map(|token| (RawMarkerAttribute::AutomationId, token.to_string())),
            )
        {
            let entry = candidates.entry((attribute, token)).or_insert((0, 0, 0, 0));
            match anchor {
                Some(TextAnchorKind::User) => entry.0 += 1,
                Some(TextAnchorKind::Assistant) => entry.1 += 1,
                None => entry.3 += 1,
            }
        }
    }
    let mut out = Vec::new();
    for ((attribute, token), (users, assistants, _, unknown)) in candidates {
        // 只有两种角色都出现且不互相污染才是有证据的候选。
        let (role, occurrences, conflicts) = if users >= 2 && assistants == 0 && unknown == 0 {
            (ContentRole::User, users, assistants)
        } else if assistants >= 2 && users == 0 && unknown == 0 {
            (ContentRole::Assistant, assistants, users)
        } else {
            continue;
        };
        out.push(RawMarkerCandidate {
            attribute,
            token,
            provisional_role: role,
            occurrences,
            message_children,
            conflicts,
        });
    }
    out.sort_by(|a, b| {
        a.attribute
            .code()
            .cmp(b.attribute.code())
            .then_with(|| a.token.cmp(&b.token))
    });
    out.dedup_by(|a, b| a.attribute == b.attribute && a.token == b.token);
    out
}

/// 从正式历史反查结构标记的单帧摘要（不含正文/摘要/线程 ID/Name）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawHistoryFrameMarkerScan {
    /// 帧别名（本机局部，不是线程 ID）。
    pub frame_alias: String,
    /// 帧声明的目标历史别名（A/B）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_alias: Option<String>,
    /// 唯一选中的消息列表容器 id（帧内 id）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_container_id: Option<String>,
    /// 列表直接子节点总数。
    pub direct_children: usize,
    /// 正文摘要只命中 User 的直接子节点数。
    pub user_children: usize,
    /// 正文摘要只命中 Assistant 的直接子节点数。
    pub assistant_children: usize,
    /// 正文摘要同时命中两种角色（歧义）的直接子节点数。
    pub ambiguous_digest_children: usize,
    /// 有正文但正式历史里查不到同摘要 Text 消息的直接子节点数。
    pub unmatched_body_children: usize,
    /// 有正文长度但缺可读摘要的直接子节点数（读不出，不得当作无正文）。
    #[serde(default)]
    pub unreadable_body_children: usize,
    /// 没有自身正文摘要的直接子节点数。
    pub no_body_children: usize,
    /// 帧被跳过时的稳定码；`None` = 本帧参与汇总。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
}

/// 一个 `(attribute, token)` 的历史反查汇总计数。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawHistoryMarkerTokenStats {
    pub attribute: RawMarkerAttribute,
    pub token: String,
    /// 同摘要只命中 User 的节点数。
    pub user_hits: usize,
    /// 同摘要只命中 Assistant 的节点数。
    pub assistant_hits: usize,
    /// 有正文但历史无同摘要 Text 消息的节点数。
    pub unmatched_body_hits: usize,
    /// 同摘要同时命中 User/Assistant（角色集合基数 >1）的节点数。
    /// 这类节点不能证明任何一侧；保留计数以阻止该 token 成为独占候选。
    #[serde(default)]
    pub ambiguous_body_hits: usize,
    /// 有正文长度但缺可读正文摘要的节点数。读不出的正文不能算作“无正文”。
    #[serde(default)]
    pub unreadable_body_hits: usize,
    /// 没有自身正文摘要的节点数。
    pub no_body_hits: usize,
}

/// 历史反查给出的角色候选（仍不是生产登记；只作证据报告）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawHistoryMarkerCandidate {
    pub attribute: RawMarkerAttribute,
    pub token: String,
    /// 由同摘要正式历史推断的角色（不是证明）。
    pub provisional_role: ContentRole,
    /// 支持该角色的节点数（同摘要角色集合基数恰为 1 的节点）。
    pub hits: usize,
    /// 观察到该 token 的帧别名（去重排序）。
    pub frames: Vec<String>,
    /// 观察层级：`list_child` 或 `depth_1`。
    pub layer: String,
    /// `true` = 只作诊断（depth-1 层），不可直接登记。
    pub diagnostic_only: bool,
}

/// 历史上只出现在无正文子节点上的 token（装饰候选；只报告、不自动登记）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawHistoryDecorationCandidate {
    pub attribute: RawMarkerAttribute,
    pub token: String,
    /// 无正文子节点上的出现次数。
    pub observations: usize,
    pub frames: Vec<String>,
}

/// [`discover_markers_from_history`] 的输出报告。
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct RawHistoryMarkerDiscovery {
    /// 每个输入帧的处理摘要（含跳过原因）。
    pub frames: Vec<RawHistoryFrameMarkerScan>,
    /// 全部 `(attribute, token)` 的汇总计数（含未达候选门槛者）。
    pub tokens: Vec<RawHistoryMarkerTokenStats>,
    /// 满足证据门槛的角色候选（`user_hits`/`assistant_hits` >= 2 且其它为 0）。
    pub role_candidates: Vec<RawHistoryMarkerCandidate>,
    /// 只报告、不自动登记的装饰候选。
    pub decoration_candidates: Vec<RawHistoryDecorationCandidate>,
    /// 仅诊断的 depth-1 候选（list_child 层零角色候选时输出）。
    pub diagnostic_candidates: Vec<RawHistoryMarkerCandidate>,
    /// 稳定诊断码。
    pub diagnostics: Vec<String>,
}

/// 历史反查中一个节点的正文归属。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryChildBodyStatus {
    /// 没有自身正文摘要。
    NoBody,
    /// 有正文长度但缺可读摘要：读不出，不得当作无正文。
    Unreadable,
    /// 有正文，但目标正式历史里没有同摘要的 Text 消息。
    Unmatched,
    /// 同摘要 Text 消息角色集合只有 User。
    User,
    /// 同摘要 Text 消息角色集合只有 Assistant。
    Assistant,
    /// 同摘要同时命中 User 与 Assistant：跳过，不归属任何一侧。
    Ambiguous,
}

/// 历史摘要角色位：User。
const HISTORY_ROLE_BIT_USER: u8 = 1;
/// 历史摘要角色位：Assistant。
const HISTORY_ROLE_BIT_ASSISTANT: u8 = 2;

/// depth-1 诊断候选的层级码（不是已登记层级，不可直接登记）。
const RAW_MARKER_LAYER_DEPTH_ONE: &str = "depth_1";

/// 帧参与历史反查的输入基底。
struct FrameHistoryBasis {
    /// 唯一选中的消息列表容器 id。
    list_container_id: String,
    /// 列表直接子节点的节点下标（按兄弟序号）。
    child_indices: Vec<usize>,
    /// 正文摘要 → 角色位（1 = User，2 = Assistant，3 = 歧义）。
    digest_roles: std::collections::BTreeMap<String, u8>,
}

/// 节点自身声明的标记 token（ClassToken 逐项 + AutomationId）。
fn node_marker_tokens(node: &RawStructureNode) -> Vec<(RawMarkerAttribute, String)> {
    node.class_tokens
        .iter()
        .map(|token| (RawMarkerAttribute::ClassToken, token.clone()))
        .chain(
            node.automation_id
                .as_deref()
                .map(|token| (RawMarkerAttribute::AutomationId, token.to_string())),
        )
        .collect()
}

/// 每个节点的直接子节点（按兄弟序号排序）。
fn ordered_child_indices(frame: &RawStructureFrame) -> Vec<Vec<usize>> {
    let mut ordered: Vec<Vec<usize>> = vec![Vec::new(); frame.nodes.len()];
    for (index, node) in frame.nodes.iter().enumerate() {
        if let Some(parent_id) = node.parent.as_deref() {
            if let Some(parent) = frame
                .nodes
                .iter()
                .position(|candidate| candidate.id == parent_id)
            {
                ordered[parent].push(index);
            }
        }
    }
    for children in ordered.iter_mut() {
        children.sort_by_key(|index| frame.nodes[*index].order);
    }
    ordered
}

/// 帧声明的 scope root（新字段优先，旧样例回退 legacy 滚动容器/唯一候选）。
///
/// 与 [`project_raw_frame`] 的解析口径一致；只返回稳定码，不修改输入。
fn frame_scope_root_id(frame: &RawStructureFrame) -> Result<String, &'static str> {
    let resolved = match frame.declared_scope_root_id() {
        Some(id) => Some(id),
        None => {
            let candidates = frame.effective_scroll_candidates();
            let mut roots: std::collections::BTreeSet<&str> = candidates
                .iter()
                .filter(|candidate| candidate.is_scope_root)
                .map(|candidate| candidate.node_id.as_str())
                .collect();
            match roots.len() {
                0 => None,
                1 => roots.pop_first().map(str::to_string),
                _ => return Err("scope_root_ambiguous"),
            }
        }
    };
    let Some(scope_root_id) = resolved else {
        return Err("scope_root_missing");
    };
    if !frame.nodes.iter().any(|node| node.id == scope_root_id) {
        return Err("scope_root_missing");
    }
    Ok(scope_root_id)
}

/// 解析一帧参与历史反查所需的基底：唯一消息列表 + 目标历史记录的摘要角色表。
fn frame_history_basis(
    bundle: &RawFrameBundle,
    frame: &RawStructureFrame,
) -> Result<FrameHistoryBasis, &'static str> {
    let scope_root_id = frame_scope_root_id(frame)?;
    let facts: Vec<MessageListNodeFacts<'_>> = frame
        .nodes
        .iter()
        .map(|node| MessageListNodeFacts {
            node_id: node.id.as_str(),
            parent_id: node.parent.as_deref(),
            has_non_empty_body: node.body_digest.is_some()
                || node.body_len.is_some_and(|len| len > 0),
        })
        .collect();
    let list_id = match select_message_list(&scope_root_id, &facts) {
        MessageListSelection::Selected { list_id, .. } => list_id,
        MessageListSelection::Absent => return Err("list_absent"),
        MessageListSelection::Ambiguous { .. } => return Err("list_ambiguous"),
    };
    let list_index = frame
        .nodes
        .iter()
        .position(|node| node.id == list_id)
        .ok_or("list_absent")?;
    let target_alias = frame
        .target_alias
        .as_deref()
        .ok_or("target_alias_missing")?;
    let mut matches = bundle
        .history
        .records
        .iter()
        .filter(|record| record.alias == target_alias);
    let record = match (matches.next(), matches.next()) {
        (Some(record), None) => record,
        (None, _) => return Err("history_record_missing"),
        (Some(_), Some(_)) => return Err("history_record_ambiguous"),
    };
    if !record.complete {
        return Err("history_record_incomplete");
    }
    let mut digest_roles: std::collections::BTreeMap<String, u8> = Default::default();
    for message in &record.messages {
        if message.kind != RawHistoryMessageKind::Text {
            continue;
        }
        let bit = match message.role {
            ContentRole::User => HISTORY_ROLE_BIT_USER,
            ContentRole::Assistant => HISTORY_ROLE_BIT_ASSISTANT,
        };
        *digest_roles.entry(message.digest.clone()).or_insert(0) |= bit;
    }
    Ok(FrameHistoryBasis {
        list_container_id: list_id,
        child_indices: ordered_child_indices(frame)[list_index].clone(),
        digest_roles,
    })
}

/// 单个节点的正文归属（用节点自身 `body_digest` + 历史摘要角色表）。
fn history_child_body_status(
    node: &RawStructureNode,
    digest_roles: &std::collections::BTreeMap<String, u8>,
) -> HistoryChildBodyStatus {
    // 采集时正文读取失败：即使长度/摘要都为空，也不能算“无正文装饰”。
    if node.read == RawReadStatus::Failed {
        return HistoryChildBodyStatus::Unreadable;
    }
    let (digest, body_len) = container_body(node);
    match digest {
        None if body_len > 0 => HistoryChildBodyStatus::Unreadable,
        None => HistoryChildBodyStatus::NoBody,
        Some(digest) => match digest_roles.get(&digest).copied().unwrap_or(0) {
            0 => HistoryChildBodyStatus::Unmatched,
            HISTORY_ROLE_BIT_USER => HistoryChildBodyStatus::User,
            HISTORY_ROLE_BIT_ASSISTANT => HistoryChildBodyStatus::Assistant,
            _ => HistoryChildBodyStatus::Ambiguous,
        },
    }
}

/// 把一个节点的标记 token 计入对应正文归属的桶（同节点重复 token 只计一次）。
fn record_history_marker_hits(
    node: &RawStructureNode,
    status: HistoryChildBodyStatus,
    frame_alias: &str,
    stats: &mut std::collections::BTreeMap<
        (RawMarkerAttribute, String),
        RawHistoryMarkerTokenStats,
    >,
    frames: &mut std::collections::BTreeMap<
        (RawMarkerAttribute, String),
        std::collections::BTreeSet<String>,
    >,
) {
    let mut seen: std::collections::BTreeSet<(RawMarkerAttribute, String)> = Default::default();
    for (attribute, token) in node_marker_tokens(node) {
        if !seen.insert((attribute, token.clone())) {
            continue;
        }
        let key = (attribute, token.clone());
        let entry = stats
            .entry(key.clone())
            .or_insert_with(|| RawHistoryMarkerTokenStats {
                attribute,
                token: token.clone(),
                user_hits: 0,
                assistant_hits: 0,
                unmatched_body_hits: 0,
                ambiguous_body_hits: 0,
                unreadable_body_hits: 0,
                no_body_hits: 0,
            });
        match status {
            HistoryChildBodyStatus::NoBody => entry.no_body_hits += 1,
            HistoryChildBodyStatus::Unreadable => entry.unreadable_body_hits += 1,
            HistoryChildBodyStatus::Unmatched => entry.unmatched_body_hits += 1,
            HistoryChildBodyStatus::User => entry.user_hits += 1,
            HistoryChildBodyStatus::Assistant => entry.assistant_hits += 1,
            HistoryChildBodyStatus::Ambiguous => entry.ambiguous_body_hits += 1,
        }
        frames
            .entry(key)
            .or_default()
            .insert(frame_alias.to_string());
    }
}

/// 从汇总计数筛出角色候选与装饰候选（同一证据门槛，只报告不登记）。
fn history_marker_candidates_from_stats(
    stats: &std::collections::BTreeMap<(RawMarkerAttribute, String), RawHistoryMarkerTokenStats>,
    frames: &std::collections::BTreeMap<
        (RawMarkerAttribute, String),
        std::collections::BTreeSet<String>,
    >,
    layer: &str,
    diagnostic_only: bool,
) -> (
    Vec<RawHistoryMarkerCandidate>,
    Vec<RawHistoryDecorationCandidate>,
) {
    let mut role_candidates = Vec::new();
    let mut decoration_candidates = Vec::new();
    for ((attribute, token), buckets) in stats {
        let observed_frames: Vec<String> = frames
            .get(&(*attribute, token.clone()))
            .map(|aliases| aliases.iter().cloned().collect())
            .unwrap_or_default();
        let role = if buckets.user_hits >= 2
            && buckets.assistant_hits == 0
            && buckets.unmatched_body_hits == 0
            && buckets.ambiguous_body_hits == 0
            && buckets.unreadable_body_hits == 0
            && buckets.no_body_hits == 0
        {
            Some((ContentRole::User, buckets.user_hits))
        } else if buckets.assistant_hits >= 2
            && buckets.user_hits == 0
            && buckets.unmatched_body_hits == 0
            && buckets.ambiguous_body_hits == 0
            && buckets.unreadable_body_hits == 0
            && buckets.no_body_hits == 0
        {
            Some((ContentRole::Assistant, buckets.assistant_hits))
        } else {
            None
        };
        if let Some((provisional_role, hits)) = role {
            role_candidates.push(RawHistoryMarkerCandidate {
                attribute: *attribute,
                token: token.clone(),
                provisional_role,
                hits,
                frames: observed_frames,
                layer: layer.to_string(),
                diagnostic_only,
            });
        } else if buckets.no_body_hits >= 1
            && buckets.user_hits == 0
            && buckets.assistant_hits == 0
            && buckets.unmatched_body_hits == 0
            && buckets.ambiguous_body_hits == 0
            && buckets.unreadable_body_hits == 0
        {
            decoration_candidates.push(RawHistoryDecorationCandidate {
                attribute: *attribute,
                token: token.clone(),
                observations: buckets.no_body_hits,
                frames: observed_frames,
            });
        }
    }
    role_candidates.sort_by(|a, b| {
        a.attribute
            .code()
            .cmp(b.attribute.code())
            .then_with(|| a.token.cmp(&b.token))
    });
    decoration_candidates.sort_by(|a, b| {
        a.attribute
            .code()
            .cmp(b.attribute.code())
            .then_with(|| a.token.cmp(&b.token))
    });
    (role_candidates, decoration_candidates)
}

/// 从正式历史（`RawFrameBundle::history`）反查列表直接子节点上的角色/装饰标记。
///
/// 证据口径（不读正文；绝不使用 `text_anchor`、显示标签或交替次序）：
/// 1. 每帧必须**唯一**选中消息列表，且 `target_alias` 对应**恰好一条** complete
///    正式历史记录（缺失/不完整/重名都跳过该帧）；
/// 2. 列表直接子节点用自身 `body_digest`（[`container_body`]）在该记录的
///    `kind == Text` 消息里查同摘要角色集合；
/// 3. 角色集合基数恰为 1 才计 User/Assistant 命中；同摘要双角色计入
///    `ambiguous_body_hits`，有长度但缺摘要计入 `unreadable_body_hits`；
///    无正文/查不到分别计 `no_body_hits` / `unmatched_body_hits`；
/// 4. 汇总 `(attribute, token)`：User 候选要求 `user_hits >= 2` 且其余计数全 0
///    （含 ambiguous/unreadable），Assistant 对称；只出现在无正文子节点上的
///    token 单列为装饰候选（仅报告，不自动登记）；
/// 5. list_child 层零角色候选时，额外输出 depth-1（列表直接子节点的直接子节点）
///    诊断候选，明确 `diagnostic_only = true`，不可直接登记。
///
/// 纯函数：只读输入，不触桌面、不写库；报告不含正文、摘要、线程 ID 或 Name。
pub fn discover_markers_from_history(bundles: &[RawFrameBundle]) -> RawHistoryMarkerDiscovery {
    use std::collections::{BTreeMap, BTreeSet};

    let mut report = RawHistoryMarkerDiscovery::default();
    let mut token_stats: BTreeMap<(RawMarkerAttribute, String), RawHistoryMarkerTokenStats> =
        Default::default();
    let mut token_frames: BTreeMap<(RawMarkerAttribute, String), BTreeSet<String>> =
        Default::default();
    let mut skipped_frames = false;

    for bundle in bundles {
        for frame in &bundle.frames {
            let mut scan = RawHistoryFrameMarkerScan {
                frame_alias: frame.alias.clone(),
                target_alias: frame.target_alias.clone(),
                list_container_id: None,
                direct_children: 0,
                user_children: 0,
                assistant_children: 0,
                ambiguous_digest_children: 0,
                unmatched_body_children: 0,
                unreadable_body_children: 0,
                no_body_children: 0,
                skip_reason: None,
            };
            match frame_history_basis(bundle, frame) {
                Err(reason) => {
                    skipped_frames = true;
                    scan.skip_reason = Some(reason.to_string());
                }
                Ok(basis) => {
                    scan.list_container_id = Some(basis.list_container_id.clone());
                    scan.direct_children = basis.child_indices.len();
                    for child_index in &basis.child_indices {
                        let node = &frame.nodes[*child_index];
                        let status = history_child_body_status(node, &basis.digest_roles);
                        match status {
                            HistoryChildBodyStatus::NoBody => scan.no_body_children += 1,
                            HistoryChildBodyStatus::Unreadable => {
                                scan.unreadable_body_children += 1
                            }
                            HistoryChildBodyStatus::Unmatched => scan.unmatched_body_children += 1,
                            HistoryChildBodyStatus::User => scan.user_children += 1,
                            HistoryChildBodyStatus::Assistant => scan.assistant_children += 1,
                            HistoryChildBodyStatus::Ambiguous => {
                                scan.ambiguous_digest_children += 1
                            }
                        }
                        record_history_marker_hits(
                            node,
                            status,
                            &frame.alias,
                            &mut token_stats,
                            &mut token_frames,
                        );
                    }
                }
            }
            report.frames.push(scan);
        }
    }
    if skipped_frames {
        report.diagnostics.push("frames_skipped".into());
    }
    let (role_candidates, decoration_candidates) = history_marker_candidates_from_stats(
        &token_stats,
        &token_frames,
        RAW_MARKER_LAYER_LIST_CHILD,
        false,
    );
    report.tokens = token_stats.into_values().collect();
    report.tokens.sort_by(|a, b| {
        a.attribute
            .code()
            .cmp(b.attribute.code())
            .then_with(|| a.token.cmp(&b.token))
    });
    report.role_candidates = role_candidates;
    report.decoration_candidates = decoration_candidates;

    if report.role_candidates.is_empty() {
        // list_child 层没有角色候选：补 depth-1（列表直接子节点的直接子节点）
        // 诊断候选，明确不可直接登记。
        report
            .diagnostics
            .push("no_list_child_role_candidates".into());
        let mut diagnostic_stats: BTreeMap<
            (RawMarkerAttribute, String),
            RawHistoryMarkerTokenStats,
        > = Default::default();
        let mut diagnostic_frames: BTreeMap<(RawMarkerAttribute, String), BTreeSet<String>> =
            Default::default();
        for bundle in bundles {
            for frame in &bundle.frames {
                let Ok(basis) = frame_history_basis(bundle, frame) else {
                    continue;
                };
                let ordered = ordered_child_indices(frame);
                for child_index in &basis.child_indices {
                    let status =
                        history_child_body_status(&frame.nodes[*child_index], &basis.digest_roles);
                    for depth_one in &ordered[*child_index] {
                        record_history_marker_hits(
                            &frame.nodes[*depth_one],
                            status,
                            &frame.alias,
                            &mut diagnostic_stats,
                            &mut diagnostic_frames,
                        );
                    }
                }
            }
        }
        let (diagnostic_candidates, _) = history_marker_candidates_from_stats(
            &diagnostic_stats,
            &diagnostic_frames,
            RAW_MARKER_LAYER_DEPTH_ONE,
            true,
        );
        report.diagnostic_candidates = diagnostic_candidates;
        if !report.diagnostic_candidates.is_empty() {
            report.diagnostics.push("depth_1_diagnostic_only".into());
        }
    }
    report
}

/// 帧回放相对正式历史的判读。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawAlignmentVerdict {
    /// 观测段完整等于目标别名历史尾部，且目标段唯一、所有竞争别名均可排除。
    Matched { target_alias: String },
    /// 目标别名历史缺失/不完整/无代际。
    TargetHistoryUnavailable(&'static str),
    /// 观测段不是目标历史尾部。
    NotTail,
    /// 观测段在目标历史里出现多次。
    AmbiguousTail,
    /// 帧的历史代际与本次历史不一致（旧帧/换代）。
    FrameGenerationMismatch,
    /// 某个竞争别名的历史可能包含同一观测段。
    CompetitorPossibleMatch { alias: String },
    /// 某个竞争别名没有独立可排除的历史（不完整/无代际/无边界）。
    CompetitorUnverifiable { alias: String },
    /// 正式帧缺少夹读 pre/post 水位。
    BracketMissing,
    /// 夹读 pre/post 不一致、边界不完整或身份形状非法。
    BracketUnstable,
    /// 夹读水位与历史记录/帧声明的摘要域不一致。
    DigestDomainMismatch,
}

impl RawAlignmentVerdict {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Matched { .. } => "raw_alignment_matched",
            Self::TargetHistoryUnavailable(reason) => reason,
            Self::NotTail => "raw_alignment_not_tail",
            Self::AmbiguousTail => "raw_alignment_ambiguous_tail",
            Self::FrameGenerationMismatch => "raw_alignment_frame_generation_mismatch",
            Self::CompetitorPossibleMatch { .. } => "raw_alignment_competitor_possible_match",
            Self::CompetitorUnverifiable { .. } => "raw_alignment_competitor_unverifiable",
            Self::BracketMissing => "raw_alignment_bracket_missing",
            Self::BracketUnstable => "raw_alignment_bracket_unstable",
            Self::DigestDomainMismatch => "raw_alignment_digest_domain_mismatch",
        }
    }

    pub fn matched(&self) -> bool {
        matches!(self, Self::Matched { .. })
    }
}

/// 把观测指纹与正式历史（按别名）做**生产同款**尾部排他对位。
///
/// 规则：
/// * 目标别名必须存在、完整、代际可核（`generation_verified` + 记录数 + 边界）；
/// * 帧必须声明拍摄时的历史代际，且与本次历史记录数/前缀摘要完全相等——
///   旧帧、换代帧、无代际声明的帧一律拒绝对位；
/// * 观测段必须完整等于目标历史尾部，且同一段在目标历史里只出现一次；
/// * 其余每个别名都必须"完整 + 代际可核 + 不含同一段"才能排除；
///   任一不可核（含第三线程读不出）→ 拒绝，不能按标题/批准名单缩小范围。
pub fn align_raw_history(
    observed: &[ContentFingerprint],
    history: &RawHistoryIndex,
    target_alias: Option<&str>,
    frame_generation: Option<&RawFrameGeneration>,
) -> RawAlignmentVerdict {
    let Some(target_alias) = target_alias else {
        return RawAlignmentVerdict::TargetHistoryUnavailable("raw_alignment_target_alias_missing");
    };
    let Some(target) = history
        .records
        .iter()
        .find(|record| record.alias == target_alias)
    else {
        return RawAlignmentVerdict::TargetHistoryUnavailable(
            "raw_alignment_target_history_missing",
        );
    };
    if observed.is_empty() {
        return RawAlignmentVerdict::TargetHistoryUnavailable("raw_alignment_observation_empty");
    }
    let Some(frame_generation) = frame_generation else {
        // 旧帧没有代际声明：无法证明它与本次历史同代际。
        return RawAlignmentVerdict::FrameGenerationMismatch;
    };
    if frame_generation.record_count != target.generation.record_count
        || target.generation.prefix_digest.as_deref()
            != Some(frame_generation.prefix_digest.as_str())
    {
        // 采集时的历史与本次提供的正式历史不是同一代际。
        return RawAlignmentVerdict::FrameGenerationMismatch;
    }
    let target_messages = match history_fingerprints(target) {
        Ok(messages) => messages,
        Err(reason) => return RawAlignmentVerdict::TargetHistoryUnavailable(reason),
    };
    if !target_messages.ends_with(observed) {
        return RawAlignmentVerdict::NotTail;
    }
    if has_possible_match(
        observed,
        &target_messages,
        Some(target_messages.len() - observed.len()),
    ) {
        return RawAlignmentVerdict::AmbiguousTail;
    }
    for other in &history.records {
        if other.alias == target_alias {
            continue;
        }
        if !other.complete
            || !other.generation.generation_verified
            || other.generation.record_count == 0
            || !other.generation.record_boundary
        {
            return RawAlignmentVerdict::CompetitorUnverifiable {
                alias: other.alias.clone(),
            };
        }
        let Ok(messages) = history_fingerprints(other) else {
            return RawAlignmentVerdict::CompetitorUnverifiable {
                alias: other.alias.clone(),
            };
        };
        if has_possible_match(observed, &messages, None) {
            return RawAlignmentVerdict::CompetitorPossibleMatch {
                alias: other.alias.clone(),
            };
        }
    }
    RawAlignmentVerdict::Matched {
        target_alias: target_alias.to_string(),
    }
}

/// 单侧 pre/post 夹读水位的形状是否合法（不看相等关系）。
///
/// parser 与正式判据共用：文件身份/完整前缀/`session_meta` 摘要都必须落在
/// 固定摘要域内，避免"形状像摘要"的任意字符串冒充代际证据。
pub fn bracket_reads_well_formed(bracket: &RawGenerationBracket) -> bool {
    [&bracket.pre, &bracket.post].iter().all(|read| {
        is_safe_structural_token(&read.file_identity)
            && is_safe_sha256_hex(&read.prefix_sha256)
            && is_safe_digest_hex(&read.session_meta_digest)
    })
}

/// 单侧夹读是否完整一致（pre == post、边界完整、形状合法）。
///
/// 只回答"这一侧自身是否稳定"，不核对它属于哪条历史记录；正式签收仍必须走
/// [`check_generation_bracket`]（目标 + 旁路 + 历史域）。
pub fn bracket_side_stable(bracket: Option<&RawGenerationBracket>) -> bool {
    let Some(bracket) = bracket else {
        return false;
    };
    if bracket.pre != bracket.post {
        return false;
    }
    [&bracket.pre, &bracket.post]
        .iter()
        .all(|read| read.record_boundary && read.record_count > 0)
        && bracket_reads_well_formed(bracket)
}

/// 校验正式帧的**目标 + 旁路**双侧夹读水位（pre/post、边界与摘要域）。
///
/// 目标侧：缺 pre/post → `BracketMissing`；pre != post 或边界不完整 →
/// `BracketUnstable`；完整前缀与 12 位 `prefix_digest` 不同域/与目标历史记录
/// 不同域 → `DigestDomainMismatch`。
///
/// 旁路侧：帧必须声明 [`RawFrameSideGeneration`]（缺失 → `BracketMissing`），
/// 旁路水位同样完整一致；旁路别名从 `history.expected_aliases` 取非目标的那个
/// （缺失/多于一个 → 拒绝）；旁路历史记录必须存在、完整、代际可核，且
/// `record_count`/`prefix_digest` 与侧声明逐项一致。
pub fn check_generation_bracket(
    frame_generation: Option<&RawFrameGeneration>,
    history: &RawHistoryIndex,
    target_alias: Option<&str>,
) -> Result<(), RawAlignmentVerdict> {
    let Some(generation) = frame_generation else {
        return Err(RawAlignmentVerdict::BracketMissing);
    };
    let Some(bracket) = generation.bracket.as_ref() else {
        return Err(RawAlignmentVerdict::BracketMissing);
    };
    if !bracket_side_stable(Some(bracket)) {
        return Err(RawAlignmentVerdict::BracketUnstable);
    }
    let Some(derived) = derived_prefix_digest_from_sha256_hex(&bracket.pre.prefix_sha256) else {
        return Err(RawAlignmentVerdict::DigestDomainMismatch);
    };
    if derived != generation.prefix_digest {
        return Err(RawAlignmentVerdict::DigestDomainMismatch);
    }
    // 帧声明必须与目标侧夹读水位同代际；离底帧没有内容指纹、不会进入尾部
    // 对齐，必须在这里独立核对，不能只靠目标历史记录反推。
    if generation.record_count != bracket.pre.record_count {
        return Err(RawAlignmentVerdict::FrameGenerationMismatch);
    }
    let Some(target_alias) = target_alias else {
        return Err(RawAlignmentVerdict::TargetHistoryUnavailable(
            "raw_alignment_target_alias_missing",
        ));
    };
    if let Some(target) = history
        .records
        .iter()
        .find(|record| record.alias == target_alias)
    {
        if target.generation.record_count != bracket.pre.record_count {
            return Err(RawAlignmentVerdict::FrameGenerationMismatch);
        }
        if !target.complete
            || !target.generation.generation_verified
            || !target.generation.record_boundary
            || target.generation.prefix_digest.as_deref() != Some(derived.as_str())
        {
            return Err(RawAlignmentVerdict::DigestDomainMismatch);
        }
    }

    // 旁路侧：必须与目标同窗成对出现，缺任一侧都不能签收。
    let Some(side) = generation.side.as_ref() else {
        return Err(RawAlignmentVerdict::BracketMissing);
    };
    if !bracket_side_stable(Some(&side.bracket)) {
        return Err(RawAlignmentVerdict::BracketUnstable);
    }
    let Some(side_derived) = derived_prefix_digest_from_sha256_hex(&side.bracket.pre.prefix_sha256)
    else {
        return Err(RawAlignmentVerdict::DigestDomainMismatch);
    };
    if side_derived != side.prefix_digest {
        return Err(RawAlignmentVerdict::DigestDomainMismatch);
    }
    let mut side_aliases = history
        .expected_aliases
        .iter()
        .filter(|alias| alias.as_str() != target_alias);
    let (Some(side_alias), None) = (side_aliases.next(), side_aliases.next()) else {
        return Err(RawAlignmentVerdict::CompetitorUnverifiable {
            alias: "expected_aliases".into(),
        });
    };
    let Some(side_record) = history
        .records
        .iter()
        .find(|record| &record.alias == side_alias)
    else {
        return Err(RawAlignmentVerdict::CompetitorUnverifiable {
            alias: side_alias.clone(),
        });
    };
    if !side_record.complete
        || !side_record.generation.generation_verified
        || !side_record.generation.record_boundary
    {
        return Err(RawAlignmentVerdict::CompetitorUnverifiable {
            alias: side_alias.clone(),
        });
    }
    if side_record.generation.record_count != side.record_count
        || side.bracket.pre.record_count != side.record_count
    {
        return Err(RawAlignmentVerdict::FrameGenerationMismatch);
    }
    if side_record.generation.prefix_digest.as_deref() != Some(side_derived.as_str()) {
        return Err(RawAlignmentVerdict::DigestDomainMismatch);
    }
    Ok(())
}

/// 校验历史索引的竞争候选完整度：未知/不完整/缺批准别名 → 不可核实。
///
/// 该项只在正式路径启用；旧样例没有这些声明，走 legacy 对齐，不因此阻断。
pub fn check_history_index_completeness(
    history: &RawHistoryIndex,
) -> Result<(), RawAlignmentVerdict> {
    if history.index_completeness != RawHistoryIndexCompleteness::Complete {
        return Err(RawAlignmentVerdict::CompetitorUnverifiable {
            alias: "index_completeness".into(),
        });
    }
    if history.unverified_competitor_count != Some(0) {
        return Err(RawAlignmentVerdict::CompetitorUnverifiable {
            alias: "unverified_competitor_count".into(),
        });
    }
    check_history_record_watermarks(history)
}

/// 校验**批准记录**的完整度/水位，不要求全局未读竞争项为零。
///
/// 与 [`check_history_index_completeness`] 的区别只有一条：本函数不检查
/// `unverified_competitor_count == Some(0)`。T6-W1 对范围外线程只能如实记为
/// `unverified`（`usedAsProof=false`，不得写成已排除）时，用本函数核对索引
/// 声明完整、批准别名 A/B 在场且各自记录完整可核；正式矩阵/同源签收仍走
/// 要求全局零竞争项的完整版本。
pub fn check_history_records_complete(
    history: &RawHistoryIndex,
) -> Result<(), RawAlignmentVerdict> {
    if history.index_completeness != RawHistoryIndexCompleteness::Complete {
        return Err(RawAlignmentVerdict::CompetitorUnverifiable {
            alias: "index_completeness".into(),
        });
    }
    check_history_record_watermarks(history)
}

/// 批准别名与记录水位核对（两份完整度检查共用）。
fn check_history_record_watermarks(history: &RawHistoryIndex) -> Result<(), RawAlignmentVerdict> {
    if history.expected_aliases.len() < 2 {
        return Err(RawAlignmentVerdict::CompetitorUnverifiable {
            alias: "expected_aliases".into(),
        });
    }
    for alias in &history.expected_aliases {
        let Some(record) = history.records.iter().find(|record| &record.alias == alias) else {
            return Err(RawAlignmentVerdict::CompetitorUnverifiable {
                alias: alias.clone(),
            });
        };
        if !record.complete
            || !record.generation.generation_verified
            || !record.generation.record_boundary
            || record.generation.record_count == 0
            || record
                .generation
                .prefix_digest
                .as_deref()
                .is_none_or(|digest| !is_safe_digest_hex(digest))
        {
            return Err(RawAlignmentVerdict::CompetitorUnverifiable {
                alias: alias.clone(),
            });
        }
    }
    Ok(())
}

/// 正式帧对齐：夹读 + 索引完整度 + 既有尾部排他。
pub fn align_raw_history_formal(
    observed: &[ContentFingerprint],
    history: &RawHistoryIndex,
    target_alias: Option<&str>,
    frame_generation: Option<&RawFrameGeneration>,
) -> RawAlignmentVerdict {
    if let Err(verdict) = check_generation_bracket(frame_generation, history, target_alias) {
        return verdict;
    }
    if let Err(verdict) = check_history_index_completeness(history) {
        return verdict;
    }
    align_raw_history(observed, history, target_alias, frame_generation)
}

fn history_fingerprints(
    record: &RawHistoryRecord,
) -> Result<Vec<ContentFingerprint>, &'static str> {
    if !record.complete
        || !record.generation.generation_verified
        || record.generation.record_count == 0
        || !record.generation.record_boundary
        || record
            .generation
            .prefix_digest
            .as_deref()
            .is_none_or(|digest| !is_safe_digest_hex(digest))
    {
        return Err("raw_alignment_target_history_unverified");
    }
    let mut out = Vec::with_capacity(record.messages.len());
    for message in &record.messages {
        match message.kind {
            RawHistoryMessageKind::Boundary => {
                out.push(ContentFingerprint::boundary());
                continue;
            }
            RawHistoryMessageKind::Uncertain => {
                out.push(ContentFingerprint::uncertain(message.role));
                continue;
            }
            RawHistoryMessageKind::Text => {}
        }
        let Some(digest) = NonBlankDigest::from_visible_hex(&message.digest) else {
            return Err("raw_alignment_target_history_invalid_digest");
        };
        out.push(ContentFingerprint {
            role: message.role,
            text_hash: digest,
        });
    }
    Ok(out)
}

// ============================================================
// 正式 rollout 血缘：索引记录 → TargetBinding（T3.3）
// ============================================================
//
// 2026-12-02 复审 Important-7：`offset >= 文件大小` 或另读一次首行
// `session_meta` 都不能证明"提交基线与证明快照是同一文件代际"。本节的
// 水位在**读索引的同一次句柄 capture** 里取得（`codex_desktop_uia_support`），
// 随 `TargetBinding` 交给编排层，在导航、提交基线与读回时逐项复核：
// * 文件身份/创建代际改变（含同长换代）→ 停；
// * 已观察前缀被重写（同长但摘要变）→ 停；
// * 文件长度或完整记录数变短（旁路截短）→ 停；
// * 只有同一代际、同一前缀的追加才允许继续。
//
// `IndexRecord` 是 T4 正在并行消费的公共结构；为保证并行期不破坏其字段
// 兼容性，这里用与 `records` 平行的 [`IndexLineage`] 承载水位，而不是给
// `IndexRecord` 加必填字段。两者由同一次 `read_index_with_lineage` 产出。
//
// 2026-12-05 证明层/索引层补齐：`IndexRecord` 增加 `rollout_read_state`
// （每条记录的读取状态，默认 Unknown 即不可排除），`ReadOnlyIndex` 增加
// `competitor_scope`（是否全部打开）。两者都是"读取事实"，不是水位；
// 手工夹具必须显式申报，默认值一律 fail-closed。

/// 一次 rollout 读取的正式记录水位（只含结构与摘要，不含正文）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FormalIndexWatermark {
    /// 卷序列号 + 文件索引（Windows `BY_HANDLE_FILE_INFORMATION`）。
    pub file_identity: (u32, u64),
    /// 文件创建时间（同长换代的独立证据）。
    pub file_created: u64,
    /// rollout 首行 `session_meta.payload.id`。
    pub session_meta_id: String,
    /// 最后一条**有换行符的完整记录**之后的字节位置。
    pub file_len: u64,
    /// 完整记录数（含 session_meta）。
    pub record_count: u64,
    /// `bytes[..file_len]` 的 SHA-256。
    pub prefix_sha256: [u8; 32],
}

impl FormalIndexWatermark {
    /// 水位字段是否足以参与代际比较。零值不是"未知"，是"没有证据"。
    pub fn is_complete(&self) -> bool {
        self.file_identity.0 != 0
            && self.file_identity.1 != 0
            && self.file_created != 0
            && !self.session_meta_id.trim().is_empty()
            && self.file_len > 0
            && self.record_count > 0
    }

    /// 相对本水位，`current` 是什么关系。
    ///
    /// `prefix_extends_verified` 必须由实际读取方给出：它表示已用同一文件句柄
    /// 重新计算并核对过 `bytes[..self.file_len]` 的 SHA-256 与记录数。
    /// 没有这份独立复核时，任何增长都只能按"前缀可能被重写"处理。
    pub fn relation_to(&self, current: &Self, prefix_extends_verified: bool) -> WatermarkRelation {
        if self.session_meta_id != current.session_meta_id
            || self.file_identity != current.file_identity
            || self.file_created != current.file_created
        {
            // 文件被替换/轮换，或同长换了一个新代际。
            return WatermarkRelation::ReplacedGeneration;
        }
        if current.file_len < self.file_len || current.record_count < self.record_count {
            return WatermarkRelation::Truncated;
        }
        if current.file_len == self.file_len {
            return if current.record_count == self.record_count
                && current.prefix_sha256 == self.prefix_sha256
            {
                WatermarkRelation::Identical
            } else {
                // 同长但内容/记录数变了：已观察前缀被重写。
                WatermarkRelation::PrefixRewritten
            };
        }
        if prefix_extends_verified {
            WatermarkRelation::Extended
        } else {
            // 长度增长但无法证明旧前缀未被改写 → 不能继续。
            WatermarkRelation::PrefixRewritten
        }
    }

    /// 是否允许把本水位之后的新增记录归入同一线程快照。
    pub fn permits_continuation(&self, current: &Self, prefix_extends_verified: bool) -> bool {
        matches!(
            self.relation_to(current, prefix_extends_verified),
            WatermarkRelation::Identical | WatermarkRelation::Extended
        )
    }
}

/// 两个水位之间的关系。破坏性分支一律停止，不尝试"再读一次碰运气"。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatermarkRelation {
    Identical,
    Extended,
    PrefixRewritten,
    Truncated,
    ReplacedGeneration,
}

impl WatermarkRelation {
    pub fn code(self) -> &'static str {
        match self {
            Self::Identical => "watermark_identical",
            Self::Extended => "watermark_extended",
            Self::PrefixRewritten => "watermark_prefix_rewritten",
            Self::Truncated => "watermark_truncated",
            Self::ReplacedGeneration => "watermark_replaced_generation",
        }
    }

    pub fn permits_continuation(self) -> bool {
        matches!(self, Self::Identical | Self::Extended)
    }
}

/// 一条线程的索引血缘：线程 ID 与同次读取的正式水位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadFormalLineage {
    pub thread_id: String,
    pub watermark: FormalIndexWatermark,
}

/// 与 [`ReadOnlyIndex::records`] 平行的索引血缘集合。
///
/// 每条 `rollout_complete` 记录都应由同一次读取产出对应条目；缺失即表示
/// "这条记录没有可复核的世代证据"，判据必须拒绝而不是退回只比标题。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexLineage {
    pub entries: Vec<ThreadFormalLineage>,
}

impl IndexLineage {
    pub fn new(entries: Vec<ThreadFormalLineage>) -> Self {
        Self { entries }
    }

    pub fn get(&self, thread_id: &str) -> Option<&ThreadFormalLineage> {
        self.entries
            .iter()
            .find(|entry| entry.thread_id == thread_id)
    }

    /// 对每条完整 rollout 记录是否都有同 ID、同 `session_meta` 的完整水位。
    pub fn is_complete_for(&self, index: &ReadOnlyIndex) -> bool {
        index.records.iter().all(|record| {
            if !record.rollout_complete {
                return true;
            }
            self.get(&record.thread_id).is_some_and(|entry| {
                entry.watermark.is_complete()
                    && entry.watermark.session_meta_id == record.thread_id
                    && record.session_meta_id.as_deref()
                        == Some(entry.watermark.session_meta_id.as_str())
            })
        })
    }
}

/// 窗口里一个侧栏行的只读观测。
///
/// # 为什么没有 "是否当前选中" 字段
///
/// 2026-11-29 实测 Windows 版：侧栏聊天行只有 `InvokePattern`，**没有
/// `SelectionItemPattern`**，`AriaProperties` 为空，`AutomationId` 为空；
/// 主内容区 `Document.Name` 是应用名（`ChatGPT`）而不是线程标题。
/// 也就是说 Windows UIA **不提供任何"哪一行是当前线程"的自报信号**。
///
/// 因此本模块不把"当前行"当作身份证据——身份只由
/// 「内容区指纹 == rollout 尾部」证明（见 [`prove_target`]）。侧栏行集只用于
/// **导航前置**（[`locate_target_row`]），不参与身份判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedRow {
    pub label_hash: NonBlankDigest,
    /// 该行是否落在可读区域内（被虚拟化排除的行不算）。
    pub readable: bool,
    /// 该行所属工作区键（`threads.cwd`）。
    ///
    /// **空串 = 本平台未暴露**（Windows 实测如此）。空串不参与对位，也不代表"匹配"。
    pub workspace_key: String,
    /// **该行所属项目组标签的哈希**——"它属于哪个项目"的窗口侧独立证据。
    ///
    /// `None` = 本平台未暴露（Windows 实测如此）。此时**不得**用请求的项目标签
    /// 反向填充——那就成了自证。计划对此的规定是：无法从窗口独立证实项目归属时，
    /// 退回到"检查全索引中的同标题记录"，由索引唯一性承担消歧。
    pub project_label_hash: Option<NonBlankDigest>,
    /// 该行所属**组实例**标识（同名项目出现两次时标签相同、组实例不同）。
    pub project_group: String,
    pub node_id: String,
}

/// 一次侧栏枚举的**数字凭证**：行集与声明必须不可分离。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnumerationCounts {
    pub nodes_visited: usize,
    pub ax_calls: usize,
    pub rows_enumerated: usize,
    pub structural_unknown: usize,
    pub budget_hit: bool,
    pub read_failed: bool,
    pub title_recheck_stable: bool,
}

impl EnumerationCounts {
    fn self_consistent(&self, delivered_rows: usize) -> bool {
        self.rows_enumerated == delivered_rows
            && self.structural_unknown == 0
            && !self.budget_hit
            && !self.read_failed
            && self.title_recheck_stable
            && self.nodes_visited > 0
            && self.ax_calls > 0
    }
}

/// 样本来源：区分"同一次采样"与"导航之后的新采样"。
///
/// 光有"两个序号相等"不够：两侧都是 `0`、或把导航前那整帧原样重放，都能骗过
/// 相等判断（复审 2026-11-29 Critical-1）。因此：
///
/// * 序号必须**非零**（0 不是"第一次"，是"没有采样记录"）；
/// * 若本动作发生过导航，`observation_seq` 必须**严格大于** `navigated_at_seq`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleProvenance {
    /// 本次动作内的采样序号（从 1 开始递增）。
    pub observation_seq: u64,
    /// 内容区样本采自第几次采样。
    pub content_observation_seq: u64,
    /// 本动作**因导航而切换**时，导航完成那一刻的采样序号。
    ///
    /// `None` = 本次动作没有导航（目标早就是当前线程）。两条路径都必须给出非零序号。
    pub navigated_at_seq: Option<u64>,
    /// 本次派发的动作令牌：真实 provider 在派发点写入，之后每一帧都携带。
    ///
    /// UIA 帧本身没有动作 ID；编排层用它与**本次派发**绑定，拒绝来自其它动作
    /// 的同宿主合法目标帧。`None` = 本动作未导航或旧提供方不提供该证据。
    pub dispatch_token: Option<u64>,
}

impl SampleProvenance {
    /// 内容区证据是否是一份可用的"当前采样"。
    fn is_fresh_and_same_sample(&self) -> bool {
        if self.observation_seq == 0 || self.content_observation_seq == 0 {
            return false;
        }
        // 侧栏与内容区必须同一次采样：否则无法断言"这一行与这段内容同属一个视图"。
        if self.content_observation_seq != self.observation_seq {
            return false;
        }
        match self.navigated_at_seq {
            // 导航过：内容必须**晚于**导航（旧帧不能充当跳转后的新证据）。
            Some(nav) => nav != 0 && self.observation_seq > nav,
            // 没导航：已是目标，序号非零即可。
            None => true,
        }
    }
}

/// 窗口样本：只读观测到的事实集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSample {
    /// 窗口所属进程的**实时**宿主身份。
    pub host: ClaimedHost,
    /// 窗口实例代际。
    pub window_generation: u64,
    /// 窗口所属进程的窗口数（必须恰为 1 才能唯一定位）。
    pub window_count: usize,
    pub window_title_hash: MessageDigest,
    pub provenance: SampleProvenance,
    pub rows: Vec<ObservedRow>,
    pub counts: EnumerationCounts,
    /// 从主内容区读到的消息指纹，按显示顺序（旧 → 新）。
    ///
    /// 空向量 = 内容区不可读，等同于"没有跳转后的新证据"，不得放行。
    pub content_fingerprints: Vec<ContentFingerprint>,
}

/// 索引遍历是否**完整**。
///
/// 光有"同名记录恰好一条"不足以说明候选列全了：查询失败、限额截断、预过滤都会让
/// 结果看起来"只有一条"。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexScanCompleteness {
    /// 遍历是否走到自然结束（未因限额/预算提前停止）。
    pub traversal_complete: bool,
    /// 是否发生过查询失败（任一候选读取异常）。
    pub query_failed: bool,
    /// 是否做过"先过滤后枚举"之类的预裁剪。
    pub prefiltered: bool,
}

impl IndexScanCompleteness {
    pub fn is_complete(&self) -> bool {
        self.traversal_complete && !self.query_failed && !self.prefiltered
    }
}

/// 一条索引记录的 rollout **读取状态**。
///
/// 这是"这条记录的内容证据到了哪一步"的如实申报，由实际读取器
/// （`codex_desktop_uia_support`）在读取时设置。判据只认
/// [`Self::OpenedComplete`]；其余状态一律不能作为"该记录不含同一观测段"的证据。
///
/// 默认值是 [`Self::Unknown`]（fail-closed）：手工构造的夹具或旧读取路径没有
/// 申报读取状态时，竞争项排除必须保留歧义，而不是假定"读过且完整"。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RolloutReadState {
    /// 未申报读取状态（旧调用方/夹具）。**不能排除**。
    #[default]
    Unknown,
    /// 已在范围内打开，完整读到底，且 `session_meta.id` 与 `threads.id` 一致。
    OpenedComplete,
    /// 已在范围内打开，但读取失败、不完整或 `session_meta.id` 与 `threads.id` 不符。
    OpenedUnreadableOrIncomplete,
    /// 范围外（未批准）记录，有 rollout 路径但**从未打开**。
    OutOfScopeUnopened,
    /// 范围外（未批准）记录，rollout 路径为空/空白——没有内容可读，但同样未核实。
    EmptyRolloutPath,
}

/// 一次索引读取覆盖的**竞争项核实范围**。
///
/// 由读取器根据"是否走完遍历 + 范围外未打开/空路径记录数"计算；判据在逐条
/// 排除竞争项之前先看它——只要范围不是全部打开且完整，`records` 里剩下的
/// 记录清单本身就不足以支撑排他。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompetitorReadScope {
    /// 未申报/读取未走完/读取失败：竞争集合是否列全都未知。**不能排除**。
    #[default]
    Unknown,
    /// 遍历完整，且每条非目标记录都已打开并完整核实（逐条是否可排除另判）。
    AllOpenedComplete,
    /// 遍历完整，但仍有未打开的竞争项（含空 rollout 路径）。
    ScopedUnverified {
        /// 未核实的范围外记录数（未打开 + 空路径）。
        unopened_count: u64,
    },
}

impl CompetitorReadScope {
    /// 稳定诊断串：`excluded` 只表示"范围已全开"，不表示每条都可排除。
    pub fn code(self) -> &'static str {
        match self {
            Self::AllOpenedComplete => "excluded",
            Self::ScopedUnverified { .. } => "unverified",
            Self::Unknown => "unknown",
        }
    }

    /// 读取范围的细粒度 wire 串（区别于 [`Self::code`] 的竞争结论口径）。
    pub fn read_scope_code(self) -> &'static str {
        match self {
            Self::AllOpenedComplete => "all_opened_complete",
            Self::ScopedUnverified { .. } => "scoped_unverified",
            Self::Unknown => "unknown",
        }
    }
}

/// 索引里一条 `threads` 记录 + 它的 rollout 可读性事实。
///
/// 正式记录的文件身份/前缀/记录水位不在本结构里：为保证与并行编排的字段
/// 兼容性，由同一次读取产出的 [`IndexLineage`] 平行承载，并在
/// [`prove_target_with_lineage`] 中带入 [`TargetBinding`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRecord {
    /// `threads.id`
    pub thread_id: String,
    pub title_hash: NonBlankDigest,
    pub cwd: String,
    /// 归档标记。归档项**不能**作为写入目标，且**仍计入同名歧义**。
    pub archived: bool,
    /// rollout 文件存在且**完整读到底**（不只是首行可解析）。
    pub rollout_complete: bool,
    /// rollout 首行 `session_meta.payload.id`（独立于 `threads.id`）。
    pub session_meta_id: Option<String>,
    /// rollout 里正式消息的**非空白正文**摘要，按文件顺序。
    ///
    /// 流式未完成、被截断、正文读不到的消息不得进入此列表。
    pub formal_messages: Vec<ContentFingerprint>,
    /// 这条记录的 rollout 读取状态。默认 [`RolloutReadState::Unknown`]：
    /// 未申报即不可排除。只有实际读取器能把它置为 `OpenedComplete`。
    pub rollout_read_state: RolloutReadState,
}

/// 只读索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOnlyIndex {
    pub records: Vec<IndexRecord>,
    pub completeness: IndexScanCompleteness,
    /// 全局诊断计数：有标题但 rollout 不可读的记录数。预检**按目标标题**
    /// 在 `records` 中判断同名不可读，不能用这个全局数永久拒绝所有目标。
    pub unreadable_same_title: usize,
    /// 索引里同名（同 `title_hash`）记录的总条数**是否已如实统计**。
    ///
    /// 设为 false 表示"同名计数不可信"（例如只统计了未归档项）。此时预检必须拒。
    pub same_title_count_reliable: bool,
    /// 非目标记录的核实范围。默认 [`CompetitorReadScope::Unknown`]：未申报即不能
    /// 用 `records` 的清单证明排他（[`prove_target_inner`] 会直接拒绝）。
    pub competitor_scope: CompetitorReadScope,
}

/// 预检通过后交出的、与窗口无关的既有事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightPass {
    /// 目标线程 ID（已与请求、`threads.id`、`session_meta.id` 三方一致）。
    pub thread_id: String,
    pub workspace_key: String,
    pub title_hash: NonBlankDigest,
    /// rollout 正式消息条数（供编排层判断"至少两组问答"的可达性）。
    pub formal_message_count: usize,
}

/// 预检结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightOutcome {
    /// 可以进入"必要时深链"阶段。
    ///
    /// **它不授权填入或提交**：那需要 [`prove_target`] 在窗口样本上成立。
    Ready(PreflightPass),
    Refused(ProofRefusal),
}

/// 拒绝原因。四档必须**彼此独立**，不得合并成笼统的"版本不支持"。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofRefusal {
    /// 无法独立证实线程 ID（无 current 行 / 行不对位 / 无 `session_meta` /
    /// 内容不是尾部 / 样本不是导航后的新证据）。
    IdentityUnverified,
    /// 历史或索引证据不足（rollout 未读完、内容不足两组问答、枚举或索引不可信）。
    HistoryIncomplete,
    /// 宿主或窗口实例换代、非官方单窗口。
    HostChanged,
    /// 存在多个可成立候选（同名多条、多个 current 行、重名导致归因不可能）。
    AmbiguousTarget,
}

impl ProofRefusal {
    /// 稳定 wire 码。手机端据此显示不同文案，绝不笼统显示"版本不支持"。
    pub fn code(self) -> &'static str {
        match self {
            Self::IdentityUnverified => "identity_unverified",
            Self::HistoryIncomplete => "history_incomplete",
            Self::HostChanged => "host_changed",
            Self::AmbiguousTarget => "ambiguous_target",
        }
    }
}

/// 现场核证结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProofOutcome {
    Verified(TargetBinding),
    Refused(ProofRefusal),
}

impl ProofOutcome {
    /// 是否已证实目标。**不等于**可写或已送达。
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified(_))
    }

    /// 拒绝码；已证实时为 `None`。
    pub fn refusal_code(&self) -> Option<&'static str> {
        match self {
            Self::Verified(_) => None,
            Self::Refused(r) => Some(r.code()),
        }
    }
}

/// 绑定的证据来源。
///
/// 单变体是刻意的：不存在"按标题绑定"这种来源可被表达出来。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingSource {
    /// 索引唯一匹配 + `session_meta.id` 二次佐证 + 内容区尾部完整对位。
    IndexUniqueWithSessionMetaAndContent,
}

/// 一次成功的绑定。它证明"这条窗口此刻加载的是这条线程"，**不**证明可写、
/// 不证明已送达，也不是可提交的放行票。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetBinding {
    pub thread_id: String,
    /// 从 rollout 首行独立取得的 `session_meta.payload.id`（与 `thread_id` 分开保存）。
    ///
    /// 有索引血缘时来自同一次句柄 capture；旧调用方没有血缘时为 `None`。
    pub session_meta_id: Option<String>,
    /// 证明帧对应的正式记录水位（文件身份/创建代际/前缀/记录数）。
    ///
    /// 提交基线、导航后复核与读回都必须用 [`Self::verify_formal_watermark`] 验证，
    /// 不能只比偏移量或文件大小。
    pub formal_watermark: Option<FormalIndexWatermark>,
    pub workspace_key: String,
    pub title_hash: NonBlankDigest,
    pub project_label_hash: NonBlankDigest,
    pub window_generation: u64,
    pub host: ClaimedHost,
    pub source: BindingSource,
    /// 结论取自第几次采样。编排层下一步动作必须用它作前置（防止拿旧结论去写）。
    pub observation_seq: u64,
}

impl TargetBinding {
    /// 提交基线/读回时复核正式水位。
    ///
    /// * `current` 是当前完整快照的水位；
    /// * `prefix_extends_verified` 由实际读取方给出（见
    ///   [`FormalIndexWatermark::relation_to`]）。
    ///
    /// 绑定没有水位、代际改变、前缀重写或截短一律拒绝；调用方必须停止后续写入，
    /// 不能重读一次试图"碰回"原代际。
    pub fn verify_formal_watermark(
        &self,
        current: &FormalIndexWatermark,
        prefix_extends_verified: bool,
    ) -> Result<WatermarkRelation, ProofRefusal> {
        let Some(baseline) = self.formal_watermark.as_ref() else {
            return Err(ProofRefusal::HistoryIncomplete);
        };
        let relation = baseline.relation_to(current, prefix_extends_verified);
        if relation.permits_continuation() {
            Ok(relation)
        } else {
            Err(ProofRefusal::HistoryIncomplete)
        }
    }
}

/// 尾部至少需要的完整问答组数（计划明写"至少两组完整问答"）。
const MIN_CONTENT_PAIRS: usize = 2;

/// **深链之前**的只读预检：只用索引与 rollout，完全不看窗口。
///
/// 它是"零深链、零填入、零提交"的第一道闸。失败时编排层必须一次桌面动作都不做
/// （不导航、不填入、不提交）。
pub fn preflight_target(expected: &ExpectedTarget, index: &ReadOnlyIndex) -> PreflightOutcome {
    preflight_target_inner(expected, index, None)
}

/// 与 [`preflight_target`] 同一套规则，另外要求目标记录带同次读取的正式水位。
///
/// 生产读取器应使用本函数：没有文件身份/前缀/记录水位的索引记录无法在提交后
/// 证明“这是同一代际的追加”，只能作为旧调用方的保守退化路径。
pub fn preflight_target_with_lineage(
    expected: &ExpectedTarget,
    index: &ReadOnlyIndex,
    lineage: &IndexLineage,
) -> PreflightOutcome {
    preflight_target_inner(expected, index, Some(lineage))
}

fn preflight_target_inner(
    expected: &ExpectedTarget,
    index: &ReadOnlyIndex,
    lineage: Option<&IndexLineage>,
) -> PreflightOutcome {
    if !expected.is_complete() {
        return PreflightOutcome::Refused(ProofRefusal::IdentityUnverified);
    }
    // 索引没走完/读失败/被预裁剪 → "只有一条同名"这个结论本身不成立。
    if !index.completeness.is_complete() {
        return PreflightOutcome::Refused(ProofRefusal::HistoryIncomplete);
    }
    if !index.same_title_count_reliable {
        // 同名计数不可信时无法排除同名的第二条候选。
        return PreflightOutcome::Refused(ProofRefusal::HistoryIncomplete);
    }
    // **按目标标题**排除不可读同名历史；不能因为别的标题有旧/坏 rollout
    // 就永久拒绝所有目标（实测 235 条历史中有 42 条别的不可读记录）。
    // **归档项也计入歧义**：仅凭"侧栏不列归档"不足以证明官方窗口当前不可能已加载
    // 它（复审 Critical-2）。因此同名候选一律纳入计数，只有唯一一条时再要求它未归档。
    let same_title: Vec<&IndexRecord> = index
        .records
        .iter()
        .filter(|r| r.title_hash == expected.title_hash)
        .collect();
    if same_title.iter().any(|r| !r.rollout_complete) {
        // 排不掉"窗口加载的是那条读不出来的同名历史"。
        return PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget);
    }
    if same_title.len() > 1 {
        return PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget);
    }
    let Some(record) = same_title.first() else {
        return PreflightOutcome::Refused(ProofRefusal::IdentityUnverified);
    };
    if index
        .records
        .iter()
        .filter(|r| r.thread_id == expected.thread_id)
        .count()
        > 1
    {
        return PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget);
    }
    if record.archived {
        // 唯一候选是归档线程 → 不能作为写入目标。
        return PreflightOutcome::Refused(ProofRefusal::IdentityUnverified);
    }
    // 索引里的 ID 必须就是请求 ID；不能"同标题另一条"顶替。
    if record.thread_id != expected.thread_id {
        return PreflightOutcome::Refused(ProofRefusal::IdentityUnverified);
    }
    // cwd 不一致 → 不同项目的同名线程，归属不可证。
    if record.cwd != expected.workspace_key {
        return PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget);
    }
    if !record.rollout_complete {
        return PreflightOutcome::Refused(ProofRefusal::HistoryIncomplete);
    }
    match record.session_meta_id.as_deref() {
        None => return PreflightOutcome::Refused(ProofRefusal::IdentityUnverified),
        Some(id) if id != expected.thread_id => {
            return PreflightOutcome::Refused(ProofRefusal::IdentityUnverified)
        }
        Some(_) => {}
    }
    if let Some(lineage) = lineage {
        if verified_lineage(lineage, record).is_err() {
            return PreflightOutcome::Refused(ProofRefusal::HistoryIncomplete);
        }
    }
    PreflightOutcome::Ready(PreflightPass {
        thread_id: record.thread_id.clone(),
        workspace_key: record.cwd.clone(),
        title_hash: record.title_hash,
        formal_message_count: record.formal_messages.len(),
    })
}

/// 要求索引记录有一条完整、同 ID、同 `session_meta` 的水位。
///
/// 缺失/不一致一律视为"没有代际证据"，不能退回只比标题或偏移量。
fn verified_lineage<'a>(
    lineage: &'a IndexLineage,
    record: &IndexRecord,
) -> Result<&'a ThreadFormalLineage, ProofRefusal> {
    let entry = lineage
        .get(&record.thread_id)
        .ok_or(ProofRefusal::HistoryIncomplete)?;
    if !entry.watermark.is_complete()
        || entry.watermark.session_meta_id != record.thread_id
        || record.session_meta_id.as_deref() != Some(entry.watermark.session_meta_id.as_str())
    {
        return Err(ProofRefusal::HistoryIncomplete);
    }
    Ok(entry)
}

/// **填入/提交之前**的现场核证：预检 + 窗口样本。
///
/// 纯函数：签名里没有任何 I/O 句柄、闭包或 `&mut`。它自身永远不会触发导航、
/// 填入或提交。
pub fn prove_target(
    expected: &ExpectedTarget,
    approved: &ApprovedWindow,
    window: &WindowSample,
    index: &ReadOnlyIndex,
) -> ProofOutcome {
    prove_target_inner(expected, approved, window, index, None)
}

/// 与 [`prove_target`] 同一套判据，另外要求目标与所有竞争记录都带索引血缘。
///
/// 生产路径应使用本函数：绑定结果会携带 `session_meta.id` 与正式水位，供
/// 提交基线和读回复核 `[`TargetBinding::verify_formal_watermark`]`。
pub fn prove_target_with_lineage(
    expected: &ExpectedTarget,
    approved: &ApprovedWindow,
    window: &WindowSample,
    index: &ReadOnlyIndex,
    lineage: &IndexLineage,
) -> ProofOutcome {
    prove_target_inner(expected, approved, window, index, Some(lineage))
}

fn prove_target_inner(
    expected: &ExpectedTarget,
    approved: &ApprovedWindow,
    window: &WindowSample,
    index: &ReadOnlyIndex,
    lineage: Option<&IndexLineage>,
) -> ProofOutcome {
    // ── 0. 批准凭据必须完整 ────────────────────────────────────────────
    if !approved.is_complete() || !window.host.is_complete() {
        return ProofOutcome::Refused(ProofRefusal::HostChanged);
    }

    // ── 1. 宿主与**窗口实例**代际都必须与批准时一致 ────────────────────
    if window.host != approved.host
        || window.window_generation != approved.window_generation
        || window.window_count != 1
    {
        return ProofOutcome::Refused(ProofRefusal::HostChanged);
    }

    // ── 2. 枚举必须自洽 ───────────────────────────────────────────────
    if !window.counts.self_consistent(window.rows.len()) {
        return ProofOutcome::Refused(ProofRefusal::HistoryIncomplete);
    }

    // ── 3. 预检（索引与 rollout，与窗口无关）──────────────────────────
    let pass = match preflight_target_inner(expected, index, lineage) {
        PreflightOutcome::Ready(p) => p,
        PreflightOutcome::Refused(r) => return ProofOutcome::Refused(r),
    };

    // ── 4. 侧栏必须**唯一**定位到目标行（导航前置，不是身份证据）──────
    //
    // Windows UIA 不暴露"哪一行是当前线程"，所以这里只回答"目标行在侧栏里
    // 是否唯一可寻址"。身份由第 6 步的内容区指纹对位证明。
    let Some(located) = locate_target_row(expected, window) else {
        return ProofOutcome::Refused(ProofRefusal::IdentityUnverified);
    };
    if located.ambiguous {
        return ProofOutcome::Refused(ProofRefusal::AmbiguousTarget);
    }

    // ── 5. 内容区证据必须是本次、且（若导航过）导航之后的采样 ──────────
    if !window.provenance.is_fresh_and_same_sample() {
        return ProofOutcome::Refused(ProofRefusal::IdentityUnverified);
    }
    if window.content_fingerprints.is_empty()
        || window
            .content_fingerprints
            .iter()
            .any(|fp| fp.is_visible_gap())
    {
        return ProofOutcome::Refused(ProofRefusal::IdentityUnverified);
    }
    if count_complete_pairs(&window.content_fingerprints) < MIN_CONTENT_PAIRS {
        return ProofOutcome::Refused(ProofRefusal::HistoryIncomplete);
    }

    // ── 6. 内容区必须**完整等于 rollout 尾部**，且该段唯一 ─────────────
    let record = index
        .records
        .iter()
        .find(|r| r.thread_id == pass.thread_id)
        .expect("预检已保证该记录存在");
    match classify_tail(&window.content_fingerprints, &record.formal_messages) {
        TailVerdict::MatchesTail => {}
        // 不是尾部 = 无法确认这就是目标线程的当前视图。
        TailVerdict::NotTail => return ProofOutcome::Refused(ProofRefusal::IdentityUnverified),
        // 是尾部但同一段在历史里出现多次 → 有多个可成立候选。
        TailVerdict::Ambiguous => return ProofOutcome::Refused(ProofRefusal::AmbiguousTarget),
    }

    // 每条竞争项都需要独立反证，而不是按目标标题/归档/批准名单筛掉。
    // 带索引血缘时还要求竞争记录自身有完整同 ID 水位：读不出来的第三线程
    // 或没有代际证据的记录一律保留歧义，不能凭标题倒推排除。
    let observed = window.content_fingerprints.as_slice();
    let target_lineage = match lineage {
        Some(lineage) => match verified_lineage(lineage, record) {
            Ok(entry) => Some(entry),
            Err(reason) => return ProofOutcome::Refused(reason),
        },
        None => None,
    };
    // 索引级闸门：只有"所有非目标记录都已打开并完整核实"的索引才能谈排他。
    // 即使 `records` 里看上去只剩 A/B，只要读取范围没有全开（C 未打开、
    // 遍历被截断或读取失败），这份清单本身就不足以证明排他。
    if index.competitor_scope != CompetitorReadScope::AllOpenedComplete {
        return ProofOutcome::Refused(ProofRefusal::AmbiguousTarget);
    }
    if index
        .records
        .iter()
        .filter(|r| r.thread_id != pass.thread_id)
        .any(|other| !competitor_exclusion(other, observed, lineage).is_excluded())
    {
        return ProofOutcome::Refused(ProofRefusal::AmbiguousTarget);
    }

    ProofOutcome::Verified(TargetBinding {
        thread_id: pass.thread_id,
        session_meta_id: target_lineage
            .map(|entry| entry.watermark.session_meta_id.clone())
            .or_else(|| record.session_meta_id.clone()),
        formal_watermark: target_lineage.map(|entry| entry.watermark.clone()),
        workspace_key: pass.workspace_key,
        title_hash: pass.title_hash,
        project_label_hash: located.project_label_hash,
        window_generation: window.window_generation,
        host: window.host.clone(),
        source: BindingSource::IndexUniqueWithSessionMetaAndContent,
        observation_seq: window.provenance.observation_seq,
    })
}

/// 竞争线程能否被独立反证排除。用于把"为什么保留歧义"变成可诊断事实。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompetitorExclusion {
    /// 完整、同 ID、带独立水位的直接历史，且观测段在其中不可能出现。
    ExcludedByIndependentHistory,
    /// 历史不完整、`session_meta` 不独立或没有水位：不能据此排除。
    MissingIndependentHistory,
    /// 观测段可能出现在它的历史里（含边界/不确定记录）。
    PossibleMatch,
}

impl CompetitorExclusion {
    pub fn code(self) -> &'static str {
        match self {
            Self::ExcludedByIndependentHistory => "competitor_excluded_by_independent_history",
            Self::MissingIndependentHistory => "competitor_missing_independent_history",
            Self::PossibleMatch => "competitor_possible_match",
        }
    }

    pub fn is_excluded(self) -> bool {
        self == Self::ExcludedByIndependentHistory
    }
}

/// 单条竞争记录的**细粒度**阻断原因。
///
/// 与 [`CompetitorExclusion`] 的三分类是同一判据的两层表达：对外证明仍用三分类，
/// 审计报告则需要区分"未打开 / 读不出 / 空路径 / 状态未申报"分别是什么原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompetitorBlockingDetail {
    /// 已打开、完整、带独立水位，且观测段不可能出现在它的历史里。
    Excluded,
    /// 观测段可能出现在它的历史里（含边界/不确定记录）。
    PossibleMatch,
    /// 范围外（未批准）记录，从未打开。
    OutOfScopeUnopened,
    /// 已打开但读取失败/不完整，或 `session_meta.id` 不独立。
    UnreadableOrIncompleteRollout,
    /// 范围外记录且 rollout 路径为空/空白——无内容可读，同样未核实。
    EmptyRolloutPath,
    /// 读取状态未申报（旧调用方/夹具）。不能当作已排除。
    UnknownState,
}

impl CompetitorBlockingDetail {
    /// 稳定诊断码。
    pub fn code(self) -> &'static str {
        match self {
            Self::Excluded => "excluded",
            Self::PossibleMatch => "possible_match",
            Self::OutOfScopeUnopened => "out_of_scope_unopened",
            Self::UnreadableOrIncompleteRollout => "unreadable_or_incomplete_rollout",
            Self::EmptyRolloutPath => "empty_rollout_path",
            Self::UnknownState => "unknown_state",
        }
    }

    pub fn is_excluded(self) -> bool {
        self == Self::Excluded
    }
}

/// 缺失独立历史的**分项计数**，用于区分"没打开"和"打开了但读不出"。
///
/// `unknown_state`（状态未申报）没有独立字段：它按不可读保守并入
/// [`Self::unreadable_or_incomplete_rollout`]，保证三项之和等于缺失总数。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompetitorMissingBreakdown {
    pub out_of_scope_unopened: u64,
    pub unreadable_or_incomplete_rollout: u64,
    pub empty_rollout_path: u64,
    /// 索引遍历未走完、查询失败或被预裁剪：上面的计数本身也不可信。
    pub index_truncated_or_failed: bool,
}

/// 一次竞争项审计的汇总。**不含线程 ID/标题/路径/正文。**
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompetitorAuditSummary {
    /// `excluded` / `unverified` / `unknown`（见 [`CompetitorReadScope::code`]）。
    pub competitor_scope: &'static str,
    pub total_non_target: u64,
    pub excluded: u64,
    pub possible_match: u64,
    pub missing_independent_history: u64,
    pub missing_breakdown: CompetitorMissingBreakdown,
}

/// 当前线程身份证据。
///
/// Windows UIA 不提供"哪一行/哪条线程是当前线程"的自报信号（见 [`ObservedRow`]），
/// 因此唯一变体就是「未观测到」。它**不能**替代竞争项排除证明：证明仍要求
/// 全部竞争记录可独立反证或如实报未核实。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentThreadIdentityEvidence {
    /// 窗口没有给出可核实的当前线程身份。
    NoneObserved,
}

impl CurrentThreadIdentityEvidence {
    pub fn code(self) -> &'static str {
        match self {
            Self::NoneObserved => "none_observed",
        }
    }
}

/// 当前 A 目标的发送前审计报告（脱敏）。
///
/// 只描述"证明与索引事实到了哪一步"：`sendable` 不包含前台/结构 profile/空稿
/// 等现场条件，调用方必须再叠加；它**不是**提交放行票。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentAPreflightReport {
    /// 报告模式版本。
    pub schema: &'static str,
    /// 目标别名（固定 `A`，不携带真实线程 ID）。
    pub target_alias: &'static str,
    /// 索引读取覆盖范围：`all_opened_complete` / `scoped_unverified` / `unknown`。
    pub index_read_scope: &'static str,
    /// 当前线程的独立身份证据：Windows 候选为 `none_observed`。
    pub independent_thread_binding: &'static str,
    /// A/B 子集内是否排他（与 C 及范围外记录无关，后者见 `competitors`）。
    pub a_b_exclusive: bool,
    /// 生产口径的"当前 A 排他"：A/B 排他 + 竞争范围全开 + 无可能匹配 + 无缺失。
    pub production_current_a_exclusive: bool,
    /// 证明层允许继续（调用方还需叠加现场条件）。
    pub sendable: bool,
    /// `excluded` / `unverified` / `unknown`。
    pub competitor_scope: &'static str,
    pub competitors: CompetitorAuditSummary,
    /// 稳定阻断码列表；为空表示没有证明层阻断。
    pub blocking_reasons: Vec<&'static str>,
    /// A 的证明拒绝码；已证实时为 `None`。
    pub proof_refusal_code: Option<&'static str>,
}

/// 报告模式版本串。
pub const CURRENT_A_PREFLIGHT_SCHEMA: &str = "tuvis.codex_uia.current_a_preflight.v1";

/// 判断任意竞争记录能否排除，并给出细粒度原因。
///
/// **先看读取状态**：只有 [`RolloutReadState::OpenedComplete`] 才进入内容判据；
/// 其余状态（含默认 `Unknown`）一律不能作为排除证据。状态标签本身也再用事实
/// 复核（`rollout_complete` 与独立 `session_meta.id`），防止标签与内容不一致。
pub fn classify_competitor(
    other: &IndexRecord,
    observed: &[ContentFingerprint],
    lineage: Option<&IndexLineage>,
) -> CompetitorBlockingDetail {
    match other.rollout_read_state {
        RolloutReadState::OpenedComplete => {}
        RolloutReadState::OpenedUnreadableOrIncomplete => {
            return CompetitorBlockingDetail::UnreadableOrIncompleteRollout
        }
        RolloutReadState::OutOfScopeUnopened => {
            return CompetitorBlockingDetail::OutOfScopeUnopened
        }
        RolloutReadState::EmptyRolloutPath => return CompetitorBlockingDetail::EmptyRolloutPath,
        RolloutReadState::Unknown => return CompetitorBlockingDetail::UnknownState,
    }
    if !other.rollout_complete || other.session_meta_id.as_deref() != Some(other.thread_id.as_str())
    {
        return CompetitorBlockingDetail::UnreadableOrIncompleteRollout;
    }
    if let Some(lineage) = lineage {
        if verified_lineage(lineage, other).is_err() {
            return CompetitorBlockingDetail::UnreadableOrIncompleteRollout;
        }
    }
    if has_possible_match(observed, &other.formal_messages, None) {
        CompetitorBlockingDetail::PossibleMatch
    } else {
        CompetitorBlockingDetail::Excluded
    }
}

/// 判断任意竞争记录能否排除。带索引血缘时还要求它自身水位完整、同 ID。
///
/// 读取状态不是 `OpenedComplete` 的记录一律按"缺独立历史"处理，不凭标题或
/// 归档标记倒推排除。
pub fn competitor_exclusion(
    other: &IndexRecord,
    observed: &[ContentFingerprint],
    lineage: Option<&IndexLineage>,
) -> CompetitorExclusion {
    match classify_competitor(other, observed, lineage) {
        CompetitorBlockingDetail::Excluded => CompetitorExclusion::ExcludedByIndependentHistory,
        CompetitorBlockingDetail::PossibleMatch => CompetitorExclusion::PossibleMatch,
        CompetitorBlockingDetail::OutOfScopeUnopened
        | CompetitorBlockingDetail::UnreadableOrIncompleteRollout
        | CompetitorBlockingDetail::EmptyRolloutPath
        | CompetitorBlockingDetail::UnknownState => CompetitorExclusion::MissingIndependentHistory,
    }
}

/// 审计索引里除目标外的全部记录，输出脱敏汇总。
///
/// `competitor_scope` 直接透传索引级读取范围；逐条结论只用于分项计数。
pub fn audit_competitors(
    target_thread_id: &str,
    observed: &[ContentFingerprint],
    index: &ReadOnlyIndex,
    lineage: Option<&IndexLineage>,
) -> CompetitorAuditSummary {
    let mut summary = CompetitorAuditSummary {
        competitor_scope: index.competitor_scope.code(),
        total_non_target: 0,
        excluded: 0,
        possible_match: 0,
        missing_independent_history: 0,
        missing_breakdown: CompetitorMissingBreakdown {
            index_truncated_or_failed: !index.completeness.is_complete(),
            ..CompetitorMissingBreakdown::default()
        },
    };
    for other in index
        .records
        .iter()
        .filter(|record| record.thread_id != target_thread_id)
    {
        summary.total_non_target += 1;
        match classify_competitor(other, observed, lineage) {
            CompetitorBlockingDetail::Excluded => summary.excluded += 1,
            CompetitorBlockingDetail::PossibleMatch => summary.possible_match += 1,
            CompetitorBlockingDetail::OutOfScopeUnopened => {
                summary.missing_independent_history += 1;
                summary.missing_breakdown.out_of_scope_unopened += 1;
            }
            CompetitorBlockingDetail::EmptyRolloutPath => {
                summary.missing_independent_history += 1;
                summary.missing_breakdown.empty_rollout_path += 1;
            }
            // 读取状态未申报按不可读保守并入，保证分项之和等于缺失总数。
            CompetitorBlockingDetail::UnknownState
            | CompetitorBlockingDetail::UnreadableOrIncompleteRollout => {
                summary.missing_independent_history += 1;
                summary.missing_breakdown.unreadable_or_incomplete_rollout += 1;
            }
        }
    }
    summary
}

/// 当前 A 的发送前审计：A/B 排他 + 全索引竞争审计。
///
/// * `a_b_exclusive`：只对 A/B 子集计算。A 必须通过与生产同源的
///   [`prove_target_with_lineage`] 判据，且 B 必须是
///   [`CompetitorBlockingDetail::Excluded`]；C 及范围外记录不参与这一项。
/// * `production_current_a_exclusive`：`a_b_exclusive` + 索引范围全开
///   （`competitor_scope == "excluded"`）+ 无可能匹配 + 无缺失独立历史。
/// * `sendable`：本函数只表达证明层结论；前台/结构 profile/空稿无附件等现场
///   条件由调用方再叠加。
/// * `identity_evidence`：Windows 只有 [`CurrentThreadIdentityEvidence::NoneObserved`]，
///   它**不能**替代竞争项排除证明，只如实记录在 `independent_thread_binding`。
///
/// 输出不含线程 ID/标题/路径/正文。
pub fn evaluate_current_a_preflight(
    expected_a: &ExpectedTarget,
    side_line_b_id: &str,
    approved: &ApprovedWindow,
    window: &WindowSample,
    index: &ReadOnlyIndex,
    lineage: &IndexLineage,
    identity_evidence: CurrentThreadIdentityEvidence,
) -> CurrentAPreflightReport {
    let observed = window.content_fingerprints.as_slice();
    let competitors = audit_competitors(&expected_a.thread_id, observed, index, Some(lineage));

    // A/B 子集索引：C 及范围外记录由上面的全索引审计单独表达。
    // 子索引声明 AllOpenedComplete 是**构造事实**——它只包含 A/B 两条都已
    // 在本轮读取中核实过的记录，不是把全局未知范围洗白。
    let ab_index = ReadOnlyIndex {
        records: index
            .records
            .iter()
            .filter(|record| {
                record.thread_id == expected_a.thread_id || record.thread_id == side_line_b_id
            })
            .cloned()
            .collect(),
        completeness: index.completeness.clone(),
        unreadable_same_title: index.unreadable_same_title,
        same_title_count_reliable: index.same_title_count_reliable,
        competitor_scope: CompetitorReadScope::AllOpenedComplete,
    };
    let a_proof = prove_target_with_lineage(expected_a, approved, window, &ab_index, lineage);
    let b_record = index
        .records
        .iter()
        .find(|record| record.thread_id == side_line_b_id);
    let b_excluded = b_record
        .is_some_and(|record| classify_competitor(record, observed, Some(lineage)).is_excluded());
    let a_b_exclusive = a_proof.is_verified() && b_excluded;

    let competitor_scope = index.competitor_scope.code();
    let production_current_a_exclusive = a_b_exclusive
        && competitor_scope == "excluded"
        && competitors.possible_match == 0
        && competitors.missing_independent_history == 0;
    // 范围未全开时硬性禁止：`unverified`/`unknown` 已在上面两条里落为 false，
    // 这里显式写成同一结论，防止以后改口径时意外放行。
    let sendable = production_current_a_exclusive
        && index.competitor_scope == CompetitorReadScope::AllOpenedComplete;

    let mut blocking_reasons = Vec::new();
    if !a_b_exclusive {
        blocking_reasons.push("a_b_not_exclusive");
    }
    if b_record.is_none() {
        blocking_reasons.push("side_b_missing");
    }
    match index.competitor_scope {
        CompetitorReadScope::AllOpenedComplete => {}
        CompetitorReadScope::ScopedUnverified { .. } => {
            blocking_reasons.push("competitor_scope_unverified");
        }
        CompetitorReadScope::Unknown => blocking_reasons.push("competitor_scope_unknown"),
    }
    if competitors.possible_match > 0 {
        blocking_reasons.push("competitor_possible_match");
    }
    if competitors.missing_independent_history > 0 {
        blocking_reasons.push("competitor_missing_independent_history");
    }
    if competitors.missing_breakdown.index_truncated_or_failed {
        blocking_reasons.push("index_truncated_or_failed");
    }

    CurrentAPreflightReport {
        schema: CURRENT_A_PREFLIGHT_SCHEMA,
        target_alias: "A",
        index_read_scope: index.competitor_scope.read_scope_code(),
        independent_thread_binding: identity_evidence.code(),
        a_b_exclusive,
        production_current_a_exclusive,
        sendable,
        competitor_scope,
        competitors,
        blocking_reasons,
        proof_refusal_code: a_proof.refusal_code(),
    }
}

/// 判断是否存在可能的连续匹配。确定边界清空进度；不确定记录可能不出现，
/// 也可能是一条同角色但正文不明的消息。取两种可能的并集，不跨确定边界。
/// 每个前缀只保留最早的可能起点，既足以证明存在，也能区分更早的替代位置
/// 与已知的精确尾段。运行成本与历史长度乘以观测长度成正比。
fn has_possible_match(
    observed: &[ContentFingerprint],
    formal: &[ContentFingerprint],
    ignored_exact_tail_start: Option<usize>,
) -> bool {
    if observed.is_empty() {
        return false;
    }
    let mut starts = vec![None::<usize>; observed.len()];
    for (index, item) in formal.iter().copied().enumerate() {
        if item.is_boundary() {
            starts.fill(None);
            continue;
        }
        for (pos, expected) in observed.iter().copied().enumerate().rev() {
            let previous = if pos == 0 {
                Some(index)
            } else {
                starts[pos - 1]
            };
            let consumes = item == expected || (item.is_uncertain() && item.role == expected.role);
            let matched = if consumes { previous } else { None };
            if pos + 1 == observed.len()
                && matched.is_some_and(|start| {
                    index + 1 != formal.len() || Some(start) != ignored_exact_tail_start
                })
            {
                return true;
            }
            starts[pos] = if item.is_uncertain() {
                match (starts[pos], matched) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
            } else {
                matched
            };
        }
    }
    false
}

/// 内容区观测与 rollout 的关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TailVerdict {
    /// 观测段**完整等于** rollout 尾部，且该段在历史里只出现一次。
    MatchesTail,
    /// 观测段不是 rollout 的尾部。
    NotTail,
    /// 观测段等于尾部，但同一段在历史里出现多次。
    Ambiguous,
}

/// 判断观测到的内容与 rollout 的关系。
///
/// # 为什么必须是"尾部完整对位"而不是"尾部对上了几条"
///
/// 反例（复审 2026-11-29 Critical-1）：`observed = [U1,A1,U2,A2]`，
/// `formal = [U1,A1,U2,A2,U3,A2b]`。尾部只对得上最后一条，整段在历史**开头**
/// 出现且位置唯一——若只看"对上了几条 > 0"就放行，等于把"窗口显示的是历史中段"
/// 误认成"窗口停在当前尾部"。那样提交后连"新消息会长在哪里"都不知道。
///
/// 唯一性仍需单独要求：若同一段在历史里出现两次（两份逐字相同的问答），则窗口
/// 展示的可能是较早那一份。
fn classify_tail(observed: &[ContentFingerprint], formal: &[ContentFingerprint]) -> TailVerdict {
    if observed.is_empty() || observed.len() > formal.len() {
        return TailVerdict::NotTail;
    }
    // ① 必须是尾部完整对位。
    if !formal.ends_with(observed) {
        return TailVerdict::NotTail;
    }
    // 排除确定尾段本身，仅寻找第二个可能的物理位置。
    if has_possible_match(observed, formal, Some(formal.len() - observed.len())) {
        return TailVerdict::Ambiguous;
    }
    TailVerdict::MatchesTail
}

/// 侧栏定位结果：目标行在行集里是否唯一可寻址。
///
/// 这是**导航前置**，不是身份证据。Windows UIA 不暴露"哪一行是当前线程"，
/// 所以这里只回答"点击哪一行才能到达目标"。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedRow {
    /// 目标行的节点标识（提供方用它去 Invoke）。
    pub node_id: String,
    /// 该行所属项目组实例。
    pub project_group: String,
    /// 该行项目标签哈希。
    ///
    /// 平台未暴露项目归属时取请求值（仅供 wire 使用）；此时
    /// `project_confirmed_from_window == false`，调用方必须知道消歧来自索引而非窗口。
    pub project_label_hash: NonBlankDigest,
    /// 项目归属是否由**窗口侧独立证据**证实（而非退回索引唯一性）。
    pub project_confirmed_from_window: bool,
    /// 是否存在多个同样成立的候选行（此时不得点击任何一个）。
    pub ambiguous: bool,
}

/// 在侧栏行集里定位目标行。
///
/// 判据（全部满足才算找到，且必须唯一）：
/// * 行可读、`label_hash` 等于请求 `title_hash`；
/// * `workspace_key` 等于请求 `workspace_key`；
/// * `project_label_hash` 等于请求 `project_label_hash`；
/// * `project_group` 非空。
///
/// 出现 0 条 → `None`（目标不在侧栏可见范围，需要导航或拒绝）；出现 >1 条 →
/// 返回 `ambiguous = true`，调用方**不得点击任何一个**。
pub fn locate_target_row(expected: &ExpectedTarget, window: &WindowSample) -> Option<LocatedRow> {
    let matches: Vec<&ObservedRow> = window
        .rows
        .iter()
        .filter(|r| {
            if !r.readable {
                return false;
            }
            // 标题必须对上。
            if r.label_hash != expected.title_hash {
                return false;
            }
            // workspace：平台暴露了就必须相等；未暴露（空串）则不参与。
            if !r.workspace_key.trim().is_empty() && r.workspace_key != expected.workspace_key {
                return false;
            }
            // 项目标签：平台暴露了就必须相等；未暴露则不参与（由索引唯一性消歧）。
            if let Some(project) = r.project_label_hash {
                if project != expected.project_label_hash {
                    return false;
                }
            }
            true
        })
        .collect();
    match matches.as_slice() {
        [] => None,
        [only] => Some(LocatedRow {
            node_id: only.node_id.clone(),
            project_group: only.project_group.clone(),
            project_label_hash: only
                .project_label_hash
                .unwrap_or(expected.project_label_hash),
            // 项目归属是否由窗口独立证实（而不是退回索引唯一性）。
            project_confirmed_from_window: only.project_label_hash.is_some()
                && !only.workspace_key.trim().is_empty(),
            ambiguous: false,
        }),
        _ => matches.first().map(|first| LocatedRow {
            node_id: first.node_id.clone(),
            project_group: first.project_group.clone(),
            project_label_hash: first
                .project_label_hash
                .unwrap_or(expected.project_label_hash),
            project_confirmed_from_window: false,
            ambiguous: true,
        }),
    }
}

/// 统计完整问答组数：每个 `User` 之后紧跟一个 `Assistant` 才算一组。
///
/// `NonBlankDigest` 无法表达空正文，因此"两侧摘要都空却算一组"在类型上不可能。
fn count_complete_pairs(items: &[ContentFingerprint]) -> usize {
    let mut pairs = 0;
    let mut i = 0;
    while i + 1 < items.len() {
        if items[i].role == ContentRole::User && items[i + 1].role == ContentRole::Assistant {
            pairs += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    const WS: &str = r"E:\LLMproject\Github\Test";
    const T1: &str = "01a17628-1111-7def-8123-000000000001";
    const T2: &str = "01a17628-2222-7def-8123-000000000002";
    const TITLE: &str = "隔离测试线程";

    fn d(text: &str) -> NonBlankDigest {
        NonBlankDigest::of_text(text).expect("测试夹具正文必须非空白")
    }

    fn host() -> ClaimedHost {
        ClaimedHost {
            pid: 14656,
            launch_generation: 1_764_337_655,
            login_session: 7,
        }
    }

    fn approved() -> ApprovedWindow {
        ApprovedWindow {
            host: host(),
            window_generation: 7,
        }
    }

    fn expected(thread: &str, title: &str) -> ExpectedTarget {
        ExpectedTarget {
            thread_id: thread.to_string(),
            workspace_key: WS.to_string(),
            title_hash: d(title),
            project_label_hash: d("Test"),
        }
    }

    fn row(title: &str) -> ObservedRow {
        ObservedRow {
            label_hash: d(title),
            readable: true,
            workspace_key: WS.to_string(),
            project_label_hash: Some(d("Test")),
            project_group: d("Test").as_hex(),
            node_id: "n1".to_string(),
        }
    }

    fn counts(rows: usize) -> EnumerationCounts {
        EnumerationCounts {
            nodes_visited: 549,
            ax_calls: 2700,
            rows_enumerated: rows,
            structural_unknown: 0,
            budget_hit: false,
            read_failed: false,
            title_recheck_stable: true,
        }
    }

    fn fp(role: ContentRole, text: &str) -> ContentFingerprint {
        ContentFingerprint::of_message(role, text).expect("夹具正文必须非空白")
    }

    fn two_pairs() -> Vec<ContentFingerprint> {
        vec![
            fp(ContentRole::User, "问一"),
            fp(ContentRole::Assistant, "答一"),
            fp(ContentRole::User, "问二"),
            fp(ContentRole::Assistant, "答二"),
        ]
    }

    fn record(thread: &str, title: &str) -> IndexRecord {
        IndexRecord {
            thread_id: thread.to_string(),
            title_hash: d(title),
            cwd: WS.to_string(),
            archived: false,
            rollout_complete: true,
            session_meta_id: Some(thread.to_string()),
            formal_messages: two_pairs(),
            // 本夹具模拟"已打开、完整读到底、session_meta 对得上"的记录。
            rollout_read_state: RolloutReadState::OpenedComplete,
        }
    }

    fn index(records: Vec<IndexRecord>) -> ReadOnlyIndex {
        ReadOnlyIndex {
            records,
            completeness: IndexScanCompleteness {
                traversal_complete: true,
                query_failed: false,
                prefiltered: false,
            },
            unreadable_same_title: 0,
            same_title_count_reliable: true,
            competitor_scope: CompetitorReadScope::AllOpenedComplete,
        }
    }

    #[test]
    fn unverified_or_default_competitor_scope_refuses_trimmed_index() {
        let mut side = record(T2, "另一条");
        side.formal_messages = vec![fp(ContentRole::User, "不同内容")];
        let mut idx = index(vec![record(T1, TITLE), side]);
        let lineage = IndexLineage::new(
            [T1, T2]
                .into_iter()
                .map(|id| ThreadFormalLineage {
                    thread_id: id.to_string(),
                    watermark: FormalIndexWatermark {
                        file_identity: (1, 2),
                        file_created: 3,
                        session_meta_id: id.to_string(),
                        file_len: 100,
                        record_count: 4,
                        prefix_sha256: [1; 32],
                    },
                })
                .collect(),
        );
        assert!(matches!(
            prove_target_with_lineage(
                &expected(T1, TITLE),
                &approved(),
                &window(TITLE, two_pairs()),
                &idx,
                &lineage
            ),
            ProofOutcome::Verified(_)
        ));
        for scope in [
            CompetitorReadScope::default(),
            CompetitorReadScope::ScopedUnverified { unopened_count: 1 },
        ] {
            idx.competitor_scope = scope;
            assert_eq!(
                prove_target_with_lineage(
                    &expected(T1, TITLE),
                    &approved(),
                    &window(TITLE, two_pairs()),
                    &idx,
                    &lineage,
                ),
                ProofOutcome::Refused(ProofRefusal::AmbiguousTarget),
            );
        }
    }

    fn prov() -> SampleProvenance {
        SampleProvenance {
            observation_seq: 2,
            content_observation_seq: 2,
            navigated_at_seq: None,
            dispatch_token: None,
        }
    }

    fn window(title: &str, content: Vec<ContentFingerprint>) -> WindowSample {
        let rows = vec![row(title), row("另一条")];
        let n = rows.len();
        WindowSample {
            host: host(),
            window_generation: 7,
            window_count: 1,
            window_title_hash: MessageDigest::of_text(title),
            provenance: prov(),
            rows,
            counts: counts(n),
            content_fingerprints: content,
        }
    }

    /// 正例夹具：预检与现场核证都通过。
    fn verified_case() -> ProofOutcome {
        prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, two_pairs()),
            &index(vec![record(T1, TITLE)]),
        )
    }

    // ==================== 正例 ====================

    #[test]
    fn preflight_and_proof_pass_on_the_clean_case() {
        let pf = preflight_target(&expected(T1, TITLE), &index(vec![record(T1, TITLE)]));
        match pf {
            PreflightOutcome::Ready(p) => {
                assert_eq!(p.thread_id, T1);
                assert_eq!(p.workspace_key, WS);
                assert_eq!(p.formal_message_count, 4);
            }
            other => panic!("预检应通过，实际 {other:?}"),
        }

        let out = verified_case();
        assert!(out.is_verified(), "应 Verified，实际 {out:?}");
        assert_eq!(out.refusal_code(), None);
        match &out {
            ProofOutcome::Verified(b) => {
                assert_eq!(b.thread_id, T1);
                assert_eq!(b.workspace_key, WS);
                assert_eq!(b.window_generation, 7);
                assert_eq!(b.host, host());
                assert_eq!(
                    b.source,
                    BindingSource::IndexUniqueWithSessionMetaAndContent
                );
                assert_eq!(b.observation_seq, 2);
                assert_eq!(b.project_label_hash, d("Test"));
            }
            other => panic!("应 Verified，实际 {other:?}"),
        }
    }

    #[test]
    fn preflight_allows_unreadable_records_with_other_titles() {
        let mut unreadable = record("old-thread", "其他标题");
        unreadable.rollout_complete = false;
        unreadable.session_meta_id = None;
        unreadable.formal_messages.clear();
        let mut idx = index(vec![record(T1, TITLE), unreadable]);
        idx.unreadable_same_title = 42;
        assert!(matches!(
            preflight_target(&expected(T1, TITLE), &idx),
            PreflightOutcome::Ready(_)
        ));
    }

    #[test]
    fn alternates_a_b_a_and_refuses_the_other_target_on_each_frame() {
        let a = record(T1, TITLE);
        let mut b = record(T2, "另一条");
        b.formal_messages[0] = fp(ContentRole::User, "B 的问题");
        let mut old = record("old", "无关旧线程");
        old.archived = true;
        old.formal_messages = vec![fp(ContentRole::Assistant, "无关旧正文")];
        let idx = index(vec![a.clone(), b.clone(), old]);
        let ea = expected(T1, TITLE);
        let eb = expected(T2, "另一条");
        for (seq, positive, negative, messages) in [
            (1, &ea, &eb, a.formal_messages.clone()),
            (2, &eb, &ea, b.formal_messages.clone()),
            (3, &ea, &eb, a.formal_messages.clone()),
        ] {
            let mut frame = window(TITLE, messages);
            frame.provenance = SampleProvenance {
                observation_seq: seq,
                content_observation_seq: seq,
                navigated_at_seq: if seq > 1 { Some(seq - 1) } else { None },
                dispatch_token: None,
            };
            assert!(prove_target(positive, &approved(), &frame, &idx).is_verified());
            assert!(!prove_target(negative, &approved(), &frame, &idx).is_verified());
        }
    }

    #[test]
    fn partial_competitor_needs_more_than_an_unrelated_title_and_readable_prefix() {
        let target = record(T1, TITLE);
        let expected = expected(T1, TITLE);
        let frame = window(TITLE, two_pairs());
        let mut old = record("third", "不同标题");
        old.archived = true;
        old.formal_messages = vec![fp(ContentRole::User, "无关旧内容")];
        assert!(prove_target(
            &expected,
            &approved(),
            &frame,
            &index(vec![target.clone(), old.clone()])
        )
        .is_verified());
        old.rollout_complete = false;
        // 标题、归档、已读前缀都一样，但未知后缀仍可能含完整观测段。
        assert_eq!(
            prove_target(
                &expected,
                &approved(),
                &frame,
                &index(vec![target.clone(), old.clone()])
            ),
            ProofOutcome::Refused(ProofRefusal::AmbiguousTarget),
        );
        old.title_hash = NonBlankDigest::missing_title();
        old.session_meta_id = None;
        old.formal_messages.clear();
        assert_eq!(
            prove_target(&expected, &approved(), &frame, &index(vec![target, old])),
            ProofOutcome::Refused(ProofRefusal::AmbiguousTarget),
        );
    }

    #[test]
    fn proof_never_joins_visible_history_across_a_question_card() {
        let observed = two_pairs();
        let mut rec = record(T1, TITLE);
        rec.formal_messages
            .insert(2, ContentFingerprint::boundary());
        assert_eq!(
            prove_target(
                &expected(T1, TITLE),
                &approved(),
                &window(TITLE, observed),
                &index(vec![rec])
            ),
            ProofOutcome::Refused(ProofRefusal::IdentityUnverified),
        );
    }

    #[test]
    fn write_proof_does_not_strip_unstructured_time_or_operation_words() {
        assert!(NonBlankDigest::of_visible_text("议程16:20").is_none());
        assert!(NonBlankDigest::of_visible_text("复制").is_some());
        assert_ne!(
            NonBlankDigest::of_visible_text("复制数据"),
            NonBlankDigest::of_visible_text("数据")
        );
    }

    #[test]
    fn uia_visible_text_strips_trailing_message_metadata() {
        for text in [
            "正文16:20",
            "正文16:21用时 2分钟 5秒",
            "正文7:35最新一条回复",
        ] {
            assert_eq!(
                normalize_uia_visible_text(text),
                normalize_uia_visible_text("正文"),
                "{text}"
            );
        }
    }

    #[test]
    fn uia_visible_text_preserves_time_inside_body() {
        assert!(normalize_uia_visible_text("会议16:20开始").contains("会议16:20开始"));
    }

    #[test]
    fn uia_visible_text_preserves_long_number_ending_in_time() {
        assert_eq!(
            normalize_uia_visible_text("编号12316:20"),
            normalize_visible_text("编号12316:20")
        );
    }

    #[test]
    fn visible_text_closes_spaces_around_fullwidth_punctuation() {
        for (spaced, unspaced) in [
            ("第一句。 第二句", "第一句。第二句"),
            ("注意： 这里", "注意：这里"),
        ] {
            assert_eq!(
                normalize_visible_text(spaced),
                normalize_visible_text(unspaced)
            );
        }
    }

    #[test]
    fn formal_fingerprint_matches_uia_message_with_metadata_and_joined_paragraphs() {
        assert_eq!(
            ContentFingerprint::of_message(ContentRole::Assistant, "可以。\n\n不过，继续。"),
            ContentFingerprint::of_uia_message(ContentRole::Assistant, "可以。不过，继续。16:20")
        );
    }

    #[test]
    fn expanded_question_card_does_not_match_uia_title_with_timestamp() {
        let formal =
            ContentFingerprint::of_message(ContentRole::Assistant, "请选择 A 或 B？\n- A\n- B")
                .unwrap();
        let uia =
            ContentFingerprint::of_uia_message(ContentRole::Assistant, "请选择 A 或 B？16:21")
                .unwrap();
        assert_ne!(formal, uia);
    }

    #[test]
    fn uia_fingerprints_with_identical_text_preserve_role() {
        let user = ContentFingerprint::of_uia_message(ContentRole::User, "正文16:20").unwrap();
        let assistant =
            ContentFingerprint::of_uia_message(ContentRole::Assistant, "正文16:20").unwrap();
        assert_ne!(user, assistant);
    }

    #[test]
    fn literal_hash_survives_indent_and_list_item_heading_stays_uncertain() {
        let fp = |body| ContentFingerprint::of_message(ContentRole::Assistant, body);
        assert!(fp("#42").is_some());
        assert_eq!(fp("#42"), fp("  #42"));
        assert_ne!(fp("#42"), fp("42"));
        assert_eq!(fp("- #42"), fp("#42"));
        assert!(fp("- ## 继续 ##").is_none());
    }

    #[test]
    fn negative_numbers_keep_the_sign_with_or_without_paragraph_indent() {
        let fp = |body| ContentFingerprint::of_message(ContentRole::Assistant, body).unwrap();
        assert_eq!(fp("-5"), fp("  -5"));
        assert_ne!(fp("-5"), fp("5"));
        assert_ne!(fp("-5"), fp("  -6"));
        assert_eq!(normalize_visible_text("-5"), "-5");
        assert_eq!(normalize_visible_text("+5"), "+5");
        assert_eq!(normalize_visible_text("- 条目"), "条目");
    }

    #[test]
    fn unverified_markdown_blocks_do_not_make_definite_fingerprints() {
        let fp = |body| ContentFingerprint::of_message(ContentRole::Assistant, body);
        for markup in [
            "## 继续 ##",
            "继续\n===",
            "继续\n-",
            "> 继续",
            "    继续",
            "1. 继续",
            "首段\n* * *\n末段",
            "| head |\n| --- |\n| cell |",
        ] {
            assert!(fp(markup).is_none(), "{markup}");
        }
        assert!(fp("继续").is_some());
        assert!(fp("版本 1. 继续").is_some());
        assert!(fp("- 一\n- 二").is_some());
    }

    #[test]
    fn fingerprints_share_link_label_character_rules_and_reject_unknown_encoding() {
        let fp = |text| ContentFingerprint::of_message(ContentRole::Assistant, text);
        assert_eq!(fp("[A·B](https://example.test)"), fp("A·B"));
        assert_eq!(fp("[A•B](https://example.test)"), fp("AB"));
        assert!(fp("x & y").is_some());
        for text in [
            "x &amp;amp; y",
            "x &#38; y",
            "x &unknown; y",
            r"A\*B",
            "<code>AB</code>",
        ] {
            assert!(fp(text).is_none(), "{text}");
        }
    }

    #[test]
    fn proof_normalizes_only_reliable_link_labels() {
        let fingerprint = |body| ContentFingerprint::of_message(ContentRole::Assistant, body);
        for supported in [
            "[继续](https://example.test)",
            "[**继续**](https://example.test)",
            "[**_继续_**](https://example.test)",
        ] {
            assert_eq!(fingerprint(supported), fingerprint("继续"), "{supported}");
        }
        for uncertain in [
            "[外层 [内层]](https://example.test)",
            "[**不配对](https://example.test)",
            "[混合 **强调**](https://example.test)",
            "[label][ref]",
            "`[label](https://example.test)`",
            "[label](https://example.test/a(b))",
            "![label](https://example.test)",
        ] {
            assert!(fingerprint(uncertain).is_none(), "{uncertain}");
        }
    }

    #[test]
    fn visible_text_digest_matches_rendered_markdown_and_whitespace() {
        for (source, rendered) in [
            ("**粗体**", "粗体"),
            ("- 项一\n- 项二", "• 项一 • 项二"),
            ("[标签](https://x)", "标签"),
            ("多余  空白\n和\t换行", "多余 空白 和 换行"),
        ] {
            assert_eq!(
                normalize_visible_text(source),
                normalize_visible_text(rendered)
            );
            assert_eq!(
                NonBlankDigest::of_visible_text(source),
                NonBlankDigest::of_visible_text(rendered)
            );
        }
        assert_ne!(
            NonBlankDigest::of_visible_text("正文一"),
            NonBlankDigest::of_visible_text("正文二")
        );
    }

    #[test]
    fn message_fingerprints_match_rendered_text_and_preserve_role() {
        for (source, rendered) in [
            ("**粗体**", "粗体"),
            ("- 项一\n- 项二", "• 项一 • 项二"),
            ("[标签](https://x)", "标签"),
            ("多余  空白\n和\t换行", "多余 空白 和 换行"),
        ] {
            assert_eq!(
                fp(ContentRole::User, source),
                fp(ContentRole::User, rendered)
            );
            assert_ne!(
                fp(ContentRole::User, source),
                fp(ContentRole::Assistant, rendered)
            );
        }
        assert!(ContentFingerprint::of_message(ContentRole::User, " \n\t").is_none());
    }

    #[test]
    fn proof_accepts_markdown_source_against_rendered_messages() {
        let mut rec = record(T1, TITLE);
        rec.formal_messages = vec![
            fp(ContentRole::User, "**问一**"),
            fp(ContentRole::Assistant, "[答一](https://x)"),
            fp(ContentRole::User, "问二"),
            fp(ContentRole::Assistant, "答二"),
        ];
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, two_pairs()),
            &index(vec![rec]),
        );
        assert!(out.is_verified(), "等价可见正文应通过，实际 {out:?}");
    }

    #[test]
    fn proof_rejects_different_rendered_message_body() {
        let mut rec = record(T1, TITLE);
        rec.formal_messages[1] = fp(ContentRole::Assistant, "**不同回答**");
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, two_pairs()),
            &index(vec![rec]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::IdentityUnverified));
    }

    // ==================== Critical-1：导航后的新样本 ====================

    /// 两个序号都是 0 → 不是"第一次采样"，是"没有采样记录"，必须拒。
    #[test]
    fn zero_sample_sequences_are_rejected() {
        let mut w = window(TITLE, two_pairs());
        w.provenance = SampleProvenance {
            observation_seq: 0,
            content_observation_seq: 0,
            navigated_at_seq: None,
            dispatch_token: None,
        };
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::IdentityUnverified));
    }

    /// 导航过的动作：内容采样必须**严格晚于**导航，否则是旧帧。
    #[test]
    fn navigated_action_requires_stream_after_navigation() {
        let mut w = window(TITLE, two_pairs());
        // 导航在 seq=3 完成，却仍提交 seq=3 的样本（同一帧）→ 旧帧。
        w.provenance = SampleProvenance {
            observation_seq: 3,
            content_observation_seq: 3,
            navigated_at_seq: Some(3),
            dispatch_token: None,
        };
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(
            out,
            ProofOutcome::Refused(ProofRefusal::IdentityUnverified),
            "导航后必须重新采样，同一序号是旧帧"
        );

        // 真正晚于导航 → 通过。
        w.provenance = SampleProvenance {
            observation_seq: 4,
            content_observation_seq: 4,
            navigated_at_seq: Some(3),
            dispatch_token: None,
        };
        assert!(prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)])
        )
        .is_verified());
    }

    /// 侧栏与内容区来自不同采样 → 无法断言同属一个视图。
    #[test]
    fn content_from_a_different_sample_than_sidebar_is_identity_unverified() {
        let mut w = window(TITLE, two_pairs());
        w.provenance.content_observation_seq = 1;
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::IdentityUnverified));
    }

    /// 空内容指纹 → 没有跳转后的新证据。
    #[test]
    fn content_region_unreadable_is_identity_unverified() {
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, vec![]),
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::IdentityUnverified));
    }

    // ==================== Critical-3：空正文不能凑问答 ====================

    /// 空白正文无法构造 `ContentFingerprint`，因此"四段空正文凑两组问答"不可能。
    #[test]
    fn blank_message_text_cannot_become_a_fingerprint() {
        for blank in ["", "   ", "\n", "\t \r\n"] {
            assert!(
                ContentFingerprint::of_message(ContentRole::User, blank).is_none(),
                "空白正文 {blank:?} 不得成为消息指纹"
            );
            assert!(NonBlankDigest::of_text(blank).is_none());
        }
        assert!(ContentFingerprint::of_message(ContentRole::User, "有内容").is_some());
    }

    /// 若两侧都只有一组"空正文"，连指纹都构造不出来，因此不可能凑出两组问答。
    ///
    /// 这条锁定 Critical-3 的攻击面：旧实现里空正文能生成合法摘要并配对成功。
    #[test]
    fn empty_text_pairs_never_satisfy_the_two_pair_requirement() {
        // 用同一份"只有空正文"的 rollout：无法构造出任何指纹。
        let empties: Vec<ContentFingerprint> = ["", " ", "\n"]
            .iter()
            .filter_map(|t| ContentFingerprint::of_message(ContentRole::User, t))
            .collect();
        assert!(empties.is_empty(), "空正文一条都不该构造出来");
        assert_eq!(count_complete_pairs(&empties), 0);
        assert!(count_complete_pairs(&empties) < MIN_CONTENT_PAIRS);
    }

    // ==================== Critical-1（尾部）：中段不得冒充尾部 ====================

    /// **复审 Critical 回归**：观测段落在历史中段时必须拒绝。
    ///
    /// 反例构造（复审 Important-1 指出上一版不够狠）：正式历史
    /// `[U1,A1,U2,A2,U3,A2]`——最后一条与观测末尾**相同**（`A2`），中间插一条 `U3`。
    /// 旧实现（`tail_matches > 0` + 任意位置唯一）会放行；新实现必须拒绝。
    #[test]
    fn observed_mid_history_never_counts_as_tail() {
        let observed = vec![
            fp(ContentRole::User, "U1"),
            fp(ContentRole::Assistant, "A1"),
            fp(ContentRole::User, "U2"),
            fp(ContentRole::Assistant, "A2"),
        ];
        let formal = vec![
            fp(ContentRole::User, "U1"),
            fp(ContentRole::Assistant, "A1"),
            fp(ContentRole::User, "U2"),
            fp(ContentRole::Assistant, "A2"),
            fp(ContentRole::User, "U3"),
            // 与观测末尾同文：这正是旧实现被骗过的那一点。
            fp(ContentRole::Assistant, "A2"),
        ];
        let mut rec = record(T1, TITLE);
        rec.formal_messages = formal.clone();
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, observed.clone()),
            &index(vec![rec]),
        );
        assert_eq!(
            out,
            ProofOutcome::Refused(ProofRefusal::IdentityUnverified),
            "观测段不是 rollout 尾部时必须拒绝（旧实现会误放行）"
        );
        assert_eq!(classify_tail(&observed, &formal), TailVerdict::NotTail);
        assert_eq!(
            classify_tail(&formal[2..], &formal),
            TailVerdict::MatchesTail
        );
        assert_eq!(classify_tail(&formal, &formal), TailVerdict::MatchesTail);
    }

    /// 观测段等于尾部，但同一段在历史里出现两次 → 歧义。
    #[test]
    fn duplicate_identical_tail_is_ambiguous_even_when_at_tail() {
        let seg = two_pairs();
        let mut formal = seg.clone();
        formal.extend(seg.clone());
        let mut rec = record(T1, TITLE);
        rec.formal_messages = formal;
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, seg.clone()),
            &index(vec![rec]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::AmbiguousTarget));
        assert_eq!(
            classify_tail(&seg, &{
                let mut f = seg.clone();
                f.extend(seg.clone());
                f
            }),
            TailVerdict::Ambiguous
        );
    }

    /// 观测段比历史长 → 不是尾部。
    #[test]
    fn observation_longer_than_history_is_not_tail() {
        let observed = two_pairs();
        let formal = vec![
            fp(ContentRole::User, "问一"),
            fp(ContentRole::Assistant, "答一"),
        ];
        assert_eq!(classify_tail(&observed, &formal), TailVerdict::NotTail);
    }

    /// 历史里有重复文本，但观测段仍是唯一尾部 → 允许放行。
    #[test]
    fn repeated_but_unique_tail_is_still_verified() {
        let formal = vec![
            fp(ContentRole::User, "同一句"),
            fp(ContentRole::Assistant, "第一次回答"),
            fp(ContentRole::User, "同一句"),
            fp(ContentRole::Assistant, "第二次回答"),
            fp(ContentRole::User, "再问"),
            fp(ContentRole::Assistant, "再答"),
        ];
        let observed = vec![
            fp(ContentRole::User, "同一句"),
            fp(ContentRole::Assistant, "第二次回答"),
            fp(ContentRole::User, "再问"),
            fp(ContentRole::Assistant, "再答"),
        ];
        let mut rec = record(T1, TITLE);
        rec.formal_messages = formal;
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, observed),
            &index(vec![rec]),
        );
        assert!(
            out.is_verified(),
            "重复文本但观测段唯一时应放行，实际 {out:?}"
        );
    }

    // ==================== Critical-3：窗口实例换代 ====================

    /// 同进程内换窗（pid/启动时刻不变，窗口代际变）→ HostChanged。
    #[test]
    fn same_process_new_window_generation_is_host_changed() {
        let mut w = window(TITLE, two_pairs());
        w.window_generation = 8;
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(
            out,
            ProofOutcome::Refused(ProofRefusal::HostChanged),
            "同进程换窗必须靠窗口代际捕获"
        );
    }

    #[test]
    fn host_field_changes_are_host_changed() {
        for (label, mutate) in [
            (
                "pid",
                (|h: &mut ClaimedHost| h.pid += 1) as fn(&mut ClaimedHost),
            ),
            ("launch_generation", |h: &mut ClaimedHost| {
                h.launch_generation += 1
            }),
            ("login_session", |h: &mut ClaimedHost| h.login_session = 99),
        ] {
            let mut w = window(TITLE, two_pairs());
            mutate(&mut w.host);
            let out = prove_target(
                &expected(T1, TITLE),
                &approved(),
                &w,
                &index(vec![record(T1, TITLE)]),
            );
            assert_eq!(
                out,
                ProofOutcome::Refused(ProofRefusal::HostChanged),
                "{label} 变化必须 HostChanged"
            );
        }
    }

    #[test]
    fn multiple_windows_is_host_changed() {
        let mut w = window(TITLE, two_pairs());
        w.window_count = 2;
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::HostChanged));
    }

    /// 零值凭据：批准值与观测值**相等但无效**，逐字段置零。
    ///
    /// 复审 Important-2：旧用例两侧不等，跳过完整性守卫也会因不相等而报同一个码，
    /// 等于没测到完整性检查。这里让两边同时置零。
    #[test]
    fn equal_but_zero_identities_are_host_changed() {
        // pid = 0（两侧一致）
        let mut h = host();
        h.pid = 0;
        let ap = ApprovedWindow {
            host: h.clone(),
            window_generation: 7,
        };
        let mut w = window(TITLE, two_pairs());
        w.host = h;
        assert_eq!(
            prove_target(
                &expected(T1, TITLE),
                &ap,
                &w,
                &index(vec![record(T1, TITLE)])
            ),
            ProofOutcome::Refused(ProofRefusal::HostChanged)
        );

        // launch_generation = 0（两侧一致）
        let mut h = host();
        h.launch_generation = 0;
        let ap = ApprovedWindow {
            host: h.clone(),
            window_generation: 7,
        };
        let mut w = window(TITLE, two_pairs());
        w.host = h;
        assert_eq!(
            prove_target(
                &expected(T1, TITLE),
                &ap,
                &w,
                &index(vec![record(T1, TITLE)])
            ),
            ProofOutcome::Refused(ProofRefusal::HostChanged)
        );

        // window_generation = 0（两侧一致）
        let ap = ApprovedWindow {
            host: host(),
            window_generation: 0,
        };
        let mut w = window(TITLE, two_pairs());
        w.window_generation = 0;
        assert_eq!(
            prove_target(
                &expected(T1, TITLE),
                &ap,
                &w,
                &index(vec![record(T1, TITLE)])
            ),
            ProofOutcome::Refused(ProofRefusal::HostChanged)
        );
    }

    // ==================== Critical-2：预检独立成闸 ====================

    /// 预检失败时**不看窗口**也能拒——这正是"零深链"的前提。
    #[test]
    fn preflight_refuses_before_any_window_observation() {
        // 同名不可读历史
        let mut unreadable = record("unreadable", TITLE);
        unreadable.rollout_complete = false;
        unreadable.session_meta_id = None;
        unreadable.formal_messages.clear();
        let mut idx = index(vec![record(T1, TITLE), unreadable]);
        idx.unreadable_same_title = 1;
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &idx),
            PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget)
        );

        // 索引不完整
        for mutate in [
            (|c: &mut IndexScanCompleteness| c.traversal_complete = false)
                as fn(&mut IndexScanCompleteness),
            |c: &mut IndexScanCompleteness| c.query_failed = true,
            |c: &mut IndexScanCompleteness| c.prefiltered = true,
        ] {
            let mut idx = index(vec![record(T1, TITLE)]);
            mutate(&mut idx.completeness);
            assert_eq!(
                preflight_target(&expected(T1, TITLE), &idx),
                PreflightOutcome::Refused(ProofRefusal::HistoryIncomplete)
            );
        }

        // 同名计数不可信
        let mut idx = index(vec![record(T1, TITLE)]);
        idx.same_title_count_reliable = false;
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &idx),
            PreflightOutcome::Refused(ProofRefusal::HistoryIncomplete)
        );

        // 目标标题的 rollout 未读完
        let mut rec = record(T1, TITLE);
        rec.rollout_complete = false;
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &index(vec![rec])),
            PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget)
        );

        // 缺 session_meta
        let mut rec = record(T1, TITLE);
        rec.session_meta_id = None;
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &index(vec![rec])),
            PreflightOutcome::Refused(ProofRefusal::IdentityUnverified)
        );

        // session_meta 指向别人
        let mut rec = record(T1, TITLE);
        rec.session_meta_id = Some(T2.to_string());
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &index(vec![rec])),
            PreflightOutcome::Refused(ProofRefusal::IdentityUnverified)
        );

        // threads.id 指向别人（session_meta 仍是 T1）
        let mut rec = record(T2, TITLE);
        rec.session_meta_id = Some(T1.to_string());
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &index(vec![rec])),
            PreflightOutcome::Refused(ProofRefusal::IdentityUnverified)
        );

        // 空白请求
        let mut e = expected(T1, TITLE);
        e.thread_id = "  ".to_string();
        assert_eq!(
            preflight_target(&e, &index(vec![record(T1, TITLE)])),
            PreflightOutcome::Refused(ProofRefusal::IdentityUnverified)
        );
        let mut e = expected(T1, TITLE);
        e.workspace_key = "   ".to_string();
        assert_eq!(
            preflight_target(&e, &index(vec![record(T1, TITLE)])),
            PreflightOutcome::Refused(ProofRefusal::IdentityUnverified)
        );
    }

    /// 两条同名（一条归档、一条活跃）→ 仍歧义。归档项不得被提前滤掉。
    #[test]
    fn archived_same_title_still_counts_toward_ambiguity() {
        let mut archived = record(T2, TITLE);
        archived.archived = true;
        let idx = index(vec![record(T1, TITLE), archived]);
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &idx),
            PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget),
            "归档同名历史无法排除，必须计入歧义"
        );
    }

    /// 唯一候选本身是归档线程 → 不能作为写入目标。
    #[test]
    fn archived_only_candidate_is_refused() {
        let mut rec = record(T1, TITLE);
        rec.archived = true;
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &index(vec![rec])),
            PreflightOutcome::Refused(ProofRefusal::IdentityUnverified)
        );
    }

    /// 两条活跃同名 → 歧义。
    #[test]
    fn duplicate_live_same_title_is_ambiguous() {
        let mut second = record(T2, TITLE);
        second.session_meta_id = Some(T2.to_string());
        assert_eq!(
            preflight_target(
                &expected(T1, TITLE),
                &index(vec![record(T1, TITLE), second])
            ),
            PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget)
        );
    }

    /// 不同项目同名：**两条 cwd 不同**的同名候选，验证不会按 cwd 提前滤掉对照项。
    ///
    /// 复审 Important-2：旧用例只有一条记录，只测了 cwd 不匹配。
    #[test]
    fn different_project_same_title_candidates_are_ambiguous() {
        let mut other = record(T2, TITLE);
        other.cwd = r"E:\LLMproject\Github\别的项目".to_string();
        other.session_meta_id = Some(T2.to_string());
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &index(vec![record(T1, TITLE), other])),
            PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget),
            "不同项目同名必须先判歧义，不能先按 cwd 筛掉对照项"
        );
    }

    /// 只有一条记录但 cwd 与请求一致时的反例：cwd 不匹配 → 归属不可证。
    #[test]
    fn single_record_with_mismatched_cwd_is_ambiguous() {
        let mut rec = record(T1, TITLE);
        rec.cwd = r"E:\LLMproject\Github\别的项目".to_string();
        assert_eq!(
            preflight_target(&expected(T1, TITLE), &index(vec![rec])),
            PreflightOutcome::Refused(ProofRefusal::AmbiguousTarget)
        );
    }

    // ==================== 侧栏定位（导航前置）====================

    /// 目标行必须唯一可寻址；行集里没有它 → 无法定位。
    #[test]
    fn locate_target_row_requires_an_exactly_matching_row() {
        let e = expected(T1, TITLE);
        // 正例：夹具里恰一行对位。
        let w = window(TITLE, two_pairs());
        let loc = locate_target_row(&e, &w).expect("应定位到目标行");
        assert!(!loc.ambiguous);
        assert_eq!(loc.node_id, "n1");
        assert_eq!(loc.project_label_hash, d("Test"));

        // 侧栏没有这条标题 → None（目标不在可见范围）。
        let w = window("完全没有的标题", two_pairs());
        assert!(locate_target_row(&e, &w).is_none());

        // 项目标签不同 → None（同名但别的项目）。
        let mut w = window(TITLE, two_pairs());
        w.rows[0].project_label_hash = Some(d("别的项目"));
        assert!(locate_target_row(&e, &w).is_none());

        // workspace 不同 → None。
        let mut w = window(TITLE, two_pairs());
        w.rows[0].workspace_key = r"E:\别的项目".to_string();
        assert!(locate_target_row(&e, &w).is_none());

        // 行不可读 → None。
        let mut w = window(TITLE, two_pairs());
        w.rows[0].readable = false;
        assert!(locate_target_row(&e, &w).is_none());
    }

    /// 同组两行同名 → 定位结果必须标歧义，调用方不得点任何一个。
    #[test]
    fn locate_target_row_marks_duplicate_rows_ambiguous() {
        let e = expected(T1, TITLE);
        let mut w = window(TITLE, two_pairs());
        let mut dup = row(TITLE);
        dup.node_id = "n2".to_string();
        w.rows.push(dup);
        let n = w.rows.len();
        w.counts = counts(n);
        let loc = locate_target_row(&e, &w).expect("应给出候选并标歧义");
        assert!(loc.ambiguous, "两行同名必须标歧义");
        // 而 prove_target 必须因此拒绝。
        assert_eq!(
            prove_target(&e, &approved(), &w, &index(vec![record(T1, TITLE)])),
            ProofOutcome::Refused(ProofRefusal::AmbiguousTarget)
        );
    }

    /// 指定 B 却仍是 A：侧栏里有 B 的行、内容区却显示 A 的历史 → 必须拒。
    ///
    /// 这是 Windows 版的核心反例：没有选中态可读，所以"没跳过去"只能靠内容区
    /// 指纹与 B 的 rollout 尾部对不上来发现。
    #[test]
    fn sidebar_shows_target_but_content_still_on_other_thread_is_refused() {
        // 侧栏：目标行在（locate 会成功）
        let w = window(TITLE, two_pairs());
        // 但内容区是另一条线程的历史（与 rollout 尾部对不上）
        let mut rec = record(T1, TITLE);
        rec.formal_messages = vec![
            fp(ContentRole::User, "别的线程问"),
            fp(ContentRole::Assistant, "别的线程答"),
            fp(ContentRole::User, "别的线程问二"),
            fp(ContentRole::Assistant, "别的线程答二"),
        ];
        let out = prove_target(&expected(T1, TITLE), &approved(), &w, &index(vec![rec]));
        assert_eq!(
            out,
            ProofOutcome::Refused(ProofRefusal::IdentityUnverified),
            "内容区对不上目标 rollout 时必须拒，即便侧栏有该行"
        );
    }

    /// 侧栏里连目标行都没有 → 身份不可证（不能靠内容区反过来"猜"）。
    #[test]
    fn missing_sidebar_row_is_identity_unverified() {
        let w = window("完全没有的标题", two_pairs());
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::IdentityUnverified));
    }

    /// 当前行项目标签与请求不一致 → 身份不可证。
    #[test]
    fn current_row_project_label_mismatch_is_identity_unverified() {
        let mut w = window(TITLE, two_pairs());
        w.rows[0].project_label_hash = Some(d("别的项目"));
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(
            out,
            ProofOutcome::Refused(ProofRefusal::IdentityUnverified),
            "项目归属必须是窗口侧独立证据对上请求"
        );
    }

    #[test]
    fn current_row_workspace_mismatch_is_identity_unverified() {
        let mut w = window(TITLE, two_pairs());
        w.rows[0].workspace_key = r"E:\别的项目".to_string();
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::IdentityUnverified));
    }

    #[test]
    fn duplicate_same_label_in_same_group_is_ambiguous() {
        let mut w = window(TITLE, two_pairs());
        let mut dup = row(TITLE);
        dup.node_id = "n2".to_string();
        w.rows.push(dup);
        let n = w.rows.len();
        w.counts = counts(n);
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &w,
            &index(vec![record(T1, TITLE)]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::AmbiguousTarget));
    }

    // ==================== 枚举可信 ====================

    #[test]
    fn broken_enumeration_is_history_incomplete() {
        let mutations: Vec<fn(&mut EnumerationCounts)> = vec![
            |c: &mut EnumerationCounts| c.rows_enumerated += 1,
            |c: &mut EnumerationCounts| c.structural_unknown = 1,
            |c: &mut EnumerationCounts| c.budget_hit = true,
            |c: &mut EnumerationCounts| c.read_failed = true,
            |c: &mut EnumerationCounts| c.title_recheck_stable = false,
            |c: &mut EnumerationCounts| c.nodes_visited = 0,
            |c: &mut EnumerationCounts| c.ax_calls = 0,
        ];
        for mutate in mutations {
            let mut w = window(TITLE, two_pairs());
            mutate(&mut w.counts);
            let out = prove_target(
                &expected(T1, TITLE),
                &approved(),
                &w,
                &index(vec![record(T1, TITLE)]),
            );
            assert_eq!(
                out,
                ProofOutcome::Refused(ProofRefusal::HistoryIncomplete),
                "枚举任一不自洽都必须拒"
            );
        }
    }

    // ==================== 内容不足 ====================

    #[test]
    fn single_content_pair_is_history_incomplete() {
        let one_pair = vec![
            fp(ContentRole::User, "问一"),
            fp(ContentRole::Assistant, "答一"),
        ];
        let mut rec = record(T1, TITLE);
        rec.formal_messages = one_pair.clone();
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, one_pair),
            &index(vec![rec]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::HistoryIncomplete));
    }

    #[test]
    fn content_mismatch_with_rollout_is_identity_unverified() {
        let mut rec = record(T1, TITLE);
        rec.formal_messages = vec![
            fp(ContentRole::User, "完全不同的问"),
            fp(ContentRole::Assistant, "完全不同的答"),
            fp(ContentRole::User, "完全不同的问二"),
            fp(ContentRole::Assistant, "完全不同的答二"),
        ];
        let out = prove_target(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, two_pairs()),
            &index(vec![rec]),
        );
        assert_eq!(out, ProofOutcome::Refused(ProofRefusal::IdentityUnverified));
    }

    // ==================== 纯函数与来源 ====================

    /// 两个函数都不接受闭包/回调/`&mut`。
    #[test]
    fn both_functions_are_pure_without_io_handles() {
        let pre: fn(&ExpectedTarget, &ReadOnlyIndex) -> PreflightOutcome = preflight_target;
        assert!(matches!(
            pre(&expected(T1, TITLE), &index(vec![record(T1, TITLE)])),
            PreflightOutcome::Ready(_)
        ));

        let f: fn(&ExpectedTarget, &ApprovedWindow, &WindowSample, &ReadOnlyIndex) -> ProofOutcome =
            prove_target;
        assert!(f(
            &expected(T1, TITLE),
            &approved(),
            &window(TITLE, two_pairs()),
            &index(vec![record(T1, TITLE)])
        )
        .is_verified());
    }

    /// 绑定来源只有一个变体——用**穷尽匹配**表达，新增变体会编译失败。
    #[test]
    fn binding_source_has_exactly_one_variant() {
        fn describe(s: BindingSource) -> &'static str {
            match s {
                BindingSource::IndexUniqueWithSessionMetaAndContent => "index_unique",
            }
        }
        assert_eq!(
            describe(BindingSource::IndexUniqueWithSessionMetaAndContent),
            "index_unique"
        );
    }

    /// 四档拒绝码逐项映射正确。
    #[test]
    fn every_refusal_maps_to_its_own_code() {
        assert_eq!(
            ProofRefusal::IdentityUnverified.code(),
            "identity_unverified"
        );
        assert_eq!(ProofRefusal::HistoryIncomplete.code(), "history_incomplete");
        assert_eq!(ProofRefusal::HostChanged.code(), "host_changed");
        assert_eq!(ProofRefusal::AmbiguousTarget.code(), "ambiguous_target");
    }

    // ==================== 摘要类型 ====================

    #[test]
    fn message_digest_rejects_empty_and_malformed() {
        assert!(MessageDigest::parse("").is_none());
        assert!(MessageDigest::parse("abc").is_none());
        assert!(MessageDigest::parse("ABCDEF123456").is_none(), "只收小写");
        assert!(MessageDigest::parse("zzzzzzzzzzzz").is_none());
        assert!(MessageDigest::parse("0123456789ab").is_some());
        assert_eq!(MessageDigest::of_text("x").as_hex().len(), 12);
    }

    /// `NonBlankDigest` 拒绝空白正文——这是"空正文凑问答"不可能成立的类型级保证。
    #[test]
    fn non_blank_digest_rejects_whitespace_only() {
        for blank in ["", " ", "\t", "\r\n", "  \t \n "] {
            assert!(
                NonBlankDigest::of_text(blank).is_none(),
                "{blank:?} 必须被拒"
            );
        }
        assert!(NonBlankDigest::of_text("a").is_some());
    }

    // ==================== 辅助函数直测 ====================

    #[test]
    fn complete_pair_counting_requires_user_then_assistant() {
        assert_eq!(count_complete_pairs(&two_pairs()), 2);
        assert_eq!(count_complete_pairs(&[]), 0);
        assert_eq!(
            count_complete_pairs(&[fp(ContentRole::Assistant, "无问之答")]),
            0
        );
        assert_eq!(
            count_complete_pairs(&[fp(ContentRole::User, "问"), fp(ContentRole::User, "又问")]),
            0
        );
    }

    #[test]
    fn tail_uniqueness_counts_only_possible_contiguous_alternatives() {
        let observed = two_pairs();
        let user_unknown = ContentFingerprint::uncertain(ContentRole::User);
        let assistant_unknown = ContentFingerprint::uncertain(ContentRole::Assistant);
        let boundary = ContentFingerprint::boundary();
        for old in [
            vec![user_unknown, boundary],
            vec![assistant_unknown, assistant_unknown],
            vec![user_unknown], // 跳过它后匹配的仍是同一个确定尾段。
        ] {
            let mut formal = old;
            formal.extend_from_slice(&observed);
            assert_eq!(classify_tail(&observed, &formal), TailVerdict::MatchesTail);
        }
        for old in [
            vec![user_unknown, observed[1], observed[2], observed[3]],
            vec![
                observed[0],
                observed[1],
                assistant_unknown,
                observed[2],
                observed[3],
            ],
        ] {
            let mut formal = old;
            formal.push(boundary);
            formal.extend_from_slice(&observed);
            assert_eq!(classify_tail(&observed, &formal), TailVerdict::Ambiguous);
        }
    }

    #[test]
    fn classify_tail_covers_all_three_verdicts() {
        let observed = two_pairs();
        assert_eq!(
            classify_tail(&observed, &observed),
            TailVerdict::MatchesTail
        );
        assert_eq!(classify_tail(&observed, &[]), TailVerdict::NotTail);
        assert_eq!(
            classify_tail(&[], &observed),
            TailVerdict::NotTail,
            "空观测不是尾部"
        );
        let mut longer = observed.clone();
        longer.push(fp(ContentRole::User, "问三"));
        assert_eq!(
            classify_tail(&longer, &observed),
            TailVerdict::NotTail,
            "观测比历史长"
        );
        let mut dup = observed.clone();
        dup.extend(observed.clone());
        assert_eq!(classify_tail(&observed, &dup), TailVerdict::Ambiguous);
    }
}

#[cfg(test)]
mod content_tail_classifier_tests {
    use super::*;

    fn sample() -> ContentTailObservation {
        let containers = [
            ContentRole::User,
            ContentRole::Assistant,
            ContentRole::User,
            ContentRole::Assistant,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, role)| MessageContainerObservation {
            container_id: format!("node-{i}"),
            parent_id: Some("list".into()),
            order: i as u32,
            kind: ListChildKind::Message,
            role: Some(role),
            role_source: RoleEvidenceSource::StructuralControl,
            body_digest_hex: Some(format!("{:012x}", i + 1)),
            body_len: 10,
            offscreen: false,
            text_complete: true,
            text_anchor: None,
        })
        .collect();
        ContentTailObservation {
            document_recognized: true,
            list_container_id: Some("list".into()),
            list_children_complete: true,
            containers,
            gap: ContentGapState::Clean,
            boundary: TailBoundaryObservation {
                last_container_is_last_child: true,
                scroll_at_end: Some(true),
                messages_below_viewport: 0,
            },
            composer_excluded: true,
            enumeration_complete: true,
            host_pid: 1,
            window_generation: 1,
            sample_seq: 1,
        }
    }

    fn watermark() -> FormalIndexWatermark {
        FormalIndexWatermark {
            file_identity: (1, 2),
            file_created: 3,
            session_meta_id: "third".into(),
            file_len: 100,
            record_count: 4,
            prefix_sha256: [1; 32],
        }
    }

    fn binding(mark: Option<FormalIndexWatermark>) -> TargetBinding {
        TargetBinding {
            thread_id: "third".into(),
            session_meta_id: Some("third".into()),
            formal_watermark: mark,
            workspace_key: "workspace".into(),
            title_hash: NonBlankDigest::of_text("title").unwrap(),
            project_label_hash: NonBlankDigest::of_text("project").unwrap(),
            window_generation: 1,
            host: ClaimedHost {
                pid: 1,
                launch_generation: 1,
                login_session: 1,
            },
            source: BindingSource::IndexUniqueWithSessionMetaAndContent,
            observation_seq: 1,
        }
    }

    #[test]
    fn content_tail_proven_preserves_structural_roles_order_and_digests() {
        let input = sample();
        let ContentTailVerdict::ProvenContiguousTail(actual) = classify_content_tail(&input) else {
            panic!("expected proven tail")
        };
        assert_eq!(actual.len(), input.containers.len());
        for (fingerprint, node) in actual.iter().zip(&input.containers) {
            assert_eq!(fingerprint.role, node.role.unwrap());
            assert_eq!(
                fingerprint.text_hash,
                NonBlankDigest::from_visible_hex(node.body_digest_hex.as_deref().unwrap()).unwrap()
            );
        }
    }

    #[test]
    fn content_tail_unrecognized_document_is_rejected() {
        let mut input = sample();
        input.document_recognized = false;
        assert_eq!(
            classify_content_tail(&input),
            ContentTailVerdict::StructureUnrecognized
        );
    }

    #[test]
    fn content_tail_empty_tree_is_rejected() {
        let mut input = sample();
        input.containers.clear();
        assert_eq!(classify_content_tail(&input), ContentTailVerdict::EmptyTree);
    }

    #[test]
    fn content_tail_incomplete_enumerations_are_rejected() {
        for list in [false, true] {
            let mut input = sample();
            if list {
                input.list_children_complete = false
            } else {
                input.enumeration_complete = false
            }
            assert_eq!(
                classify_content_tail(&input),
                ContentTailVerdict::EnumerationIncomplete
            );
        }
    }

    #[test]
    fn content_tail_reused_or_out_of_order_nodes_are_rejected() {
        for reuse in [false, true] {
            let mut input = sample();
            if reuse {
                input.containers[1].container_id = input.containers[0].container_id.clone()
            } else {
                input.containers.swap(0, 1)
            }
            assert_eq!(
                classify_content_tail(&input),
                ContentTailVerdict::NodeReuseOrOrderBroken
            );
        }
    }

    #[test]
    fn content_tail_virtualized_mid_gap_is_rejected() {
        let mut input = sample();
        input.gap = ContentGapState::Virtualized;
        assert_eq!(classify_content_tail(&input), ContentTailVerdict::MidGap);
    }

    #[test]
    fn content_tail_missing_bottom_evidence_is_rejected() {
        for case in 0..3 {
            let mut input = sample();
            match case {
                0 => input.boundary.last_container_is_last_child = false,
                1 => input.boundary.messages_below_viewport = 1,
                _ => {
                    input.boundary.last_container_is_last_child = false;
                    input.boundary.scroll_at_end = Some(false);
                }
            }
            assert_eq!(classify_content_tail(&input), ContentTailVerdict::NotTail);
        }
    }

    #[test]
    fn content_tail_text_anchor_role_is_rejected() {
        let mut input = sample();
        input.containers[0].role_source = RoleEvidenceSource::TextAnchorOnly;
        assert_eq!(
            classify_content_tail(&input),
            ContentTailVerdict::RoleFromTextRejected
        );
    }

    #[test]
    fn content_tail_structural_cards_break_contiguity() {
        for kind in [
            ListChildKind::QuestionCard,
            ListChildKind::ApprovalCard,
            ListChildKind::Tool,
        ] {
            let mut input = sample();
            input.containers[2].kind = kind;
            assert_eq!(classify_content_tail(&input), ContentTailVerdict::MidGap);
        }
    }

    #[test]
    fn content_tail_third_thread_requires_independent_history() {
        let observed = classify_content_tail(&sample())
            .proven_fingerprints()
            .unwrap()
            .to_vec();
        let mut other = IndexRecord {
            thread_id: "third".into(),
            title_hash: NonBlankDigest::of_text("unrelated title").unwrap(),
            cwd: "other".into(),
            archived: true,
            rollout_complete: false,
            session_meta_id: None,
            formal_messages: vec![],
            // 本用例逐段验证"已打开记录"的事实判据；读取状态固定为已打开。
            rollout_read_state: RolloutReadState::OpenedComplete,
        };
        let lineage = IndexLineage {
            entries: vec![ThreadFormalLineage {
                thread_id: "third".into(),
                watermark: watermark(),
            }],
        };
        assert_eq!(
            competitor_exclusion(&other, &observed, Some(&lineage)),
            CompetitorExclusion::MissingIndependentHistory
        );
        other.rollout_complete = true;
        other.session_meta_id = Some("third".into());
        assert_eq!(
            competitor_exclusion(&other, &observed, Some(&IndexLineage::default())),
            CompetitorExclusion::MissingIndependentHistory
        );
        other.formal_messages = observed.clone();
        assert_eq!(
            competitor_exclusion(&other, &observed, Some(&lineage)),
            CompetitorExclusion::PossibleMatch
        );
        other.formal_messages =
            vec![ContentFingerprint::of_message(ContentRole::Assistant, "different").unwrap()];
        assert_eq!(
            competitor_exclusion(&other, &observed, Some(&lineage)),
            CompetitorExclusion::ExcludedByIndependentHistory
        );
    }

    #[test]
    fn content_tail_watermark_relations_and_binding_enforce_lineage() {
        let base = watermark();
        let mut extended = base.clone();
        extended.file_len += 10;
        extended.record_count += 1;
        extended.prefix_sha256 = [2; 32];
        let mut rewritten = base.clone();
        rewritten.prefix_sha256 = [2; 32];
        let mut truncated = base.clone();
        truncated.file_len -= 1;
        let mut replaced = base.clone();
        replaced.file_identity.1 += 1;
        let bound = binding(Some(base.clone()));
        for (current, verified, relation, allowed) in [
            (&base, false, WatermarkRelation::Identical, true),
            (&extended, true, WatermarkRelation::Extended, true),
            (&extended, false, WatermarkRelation::PrefixRewritten, false),
            (&rewritten, false, WatermarkRelation::PrefixRewritten, false),
            (&truncated, false, WatermarkRelation::Truncated, false),
            (
                &replaced,
                false,
                WatermarkRelation::ReplacedGeneration,
                false,
            ),
        ] {
            assert_eq!(base.relation_to(current, verified), relation);
            assert_eq!(
                bound.verify_formal_watermark(current, verified).is_ok(),
                allowed
            );
        }
        assert!(binding(None).verify_formal_watermark(&base, true).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn content_tail_production_static_capability_stays_closed() {
        assert!(!crate::services::codex_desktop_uia_windows::real::production_structure_reader_available());
        assert_eq!(
            crate::remote::codex_uia_scope::new_write_proof_refusal(),
            Some("uia_thread_proof_unavailable")
        );
    }
}

#[cfg(test)]
mod raw_frame_tests {
    use super::*;

    fn node(
        id: &str,
        parent: Option<&str>,
        order: u32,
        digest: Option<&str>,
        anchor: Option<TextAnchorKind>,
    ) -> RawStructureNode {
        RawStructureNode {
            id: id.to_string(),
            parent: parent.map(str::to_string),
            order,
            control_type: if digest.is_some() { 50020 } else { 50026 },
            class_tokens: Vec::new(),
            automation_id: None,
            read: RawReadStatus::Complete,
            is_text_control: digest.is_some(),
            offscreen: Some(false),
            body_digest: digest.map(str::to_string),
            body_len: digest.map(|_| 10),
            text_anchor: anchor,
        }
    }

    /// 合成"已登记"档案：两个角色标记 + 滚动观测。
    fn registered_profile() -> RawProfileDeclaration {
        RawProfileDeclaration {
            mode: RawProfileMode::Registered,
            profile_id: Some("synthetic-p1".into()),
            package_family: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
            package_build: Some("26.1120.6357.0".into()),
            build_registered: true,
            replay_version: RAW_FRAME_VERSION,
            break_rules: vec!["synthetic_list_child_is_the_only_layer".into()],
            role_markers: vec![
                RawRoleMarker {
                    attribute: RawMarkerAttribute::ClassToken,
                    token: "synthetic-user-turn".into(),
                    role: ContentRole::User,
                    layer: Some(RAW_MARKER_LAYER_LIST_CHILD.into()),
                },
                RawRoleMarker {
                    attribute: RawMarkerAttribute::ClassToken,
                    token: "synthetic-assistant-turn".into(),
                    role: ContentRole::Assistant,
                    layer: Some(RAW_MARKER_LAYER_LIST_CHILD.into()),
                },
            ],
            break_markers: vec![],
            decoration_markers: vec![],
            sample_digest: Some("0123456789ab".into()),
            sample_digest_domain: None,
            rule_digest: None,
            expected_scope_digest: None,
            ui_variant: None,
            expected_scope_origin: None,
        }
    }

    /// 一帧四消息：列表容器 n0，四个直接子节点 n1..n4。
    fn frame_with_roles() -> RawStructureFrame {
        let mut frame = RawStructureFrame {
            alias: "f1".into(),
            seq: 1,
            expectation: RawFrameExpectation::Any,
            target_alias: Some("A".into()),
            formal_generation: Some(RawFrameGeneration {
                record_count: 6,
                prefix_digest: "abcdefabcdef".into(),
                bracket: None,
                side: None,
            }),
            document_recognized: true,
            composer_excluded: true,
            enumeration_complete: true,
            list_children_complete: true,
            nodes: vec![node("n0", None, 0, None, None)],
            scope_root_id: Some("n0".into()),
            scope_root_origin: None,
            scroll_candidates: Vec::new(),
            scroll: Some(RawScrollObservation {
                container_id: "n0".into(),
                vertical_percent: Some(100),
                at_end: Some(true),
            }),
            host_pid: 0,
            window_generation: 0,
            captured_at_unix_ms: None,
            diagnostics: vec![],
        };
        for (index, (token, digest)) in [
            ("synthetic-user-turn", "000000000001"),
            ("synthetic-assistant-turn", "000000000002"),
            ("synthetic-user-turn", "000000000003"),
            ("synthetic-assistant-turn", "000000000004"),
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("n{}", index + 1);
            let mut child = node(&id, Some("n0"), index as u32, Some(digest), None);
            child.is_text_control = true;
            child.class_tokens = vec![token.to_string()];
            frame.nodes.push(child);
        }
        frame
    }

    fn history_record(alias: &str, messages: &[(ContentRole, &str)]) -> RawHistoryRecord {
        RawHistoryRecord {
            alias: alias.into(),
            messages: messages
                .iter()
                .map(|(role, digest)| RawHistoryMessage {
                    role: *role,
                    digest: (*digest).to_string(),
                    len: Some(10),
                    kind: RawHistoryMessageKind::Text,
                })
                .collect(),
            complete: true,
            generation: RawFormalGeneration {
                generation_verified: true,
                record_count: messages.len() as u64 + 1,
                prefix_digest: Some("abcdefabcdef".into()),
                record_boundary: true,
            },
        }
    }

    /// 由历史记录派生帧代际声明（导出侧在同一读取里取得这两项）。
    fn generation_of(record: &RawHistoryRecord) -> RawFrameGeneration {
        RawFrameGeneration {
            record_count: record.generation.record_count,
            prefix_digest: record
                .generation
                .prefix_digest
                .clone()
                .expect("测试历史必须带前缀摘要"),
            bracket: None,
            side: None,
        }
    }

    fn bundle(frame: RawStructureFrame, profile: RawProfileDeclaration) -> RawFrameBundle {
        RawFrameBundle {
            schema: RAW_FRAME_SCHEMA.into(),
            version: RAW_FRAME_VERSION,
            export_status: RawExportStatus::Captured,
            capture: RawCaptureIdentity {
                package_family: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
                package_version: Some("26.1120.6357.0".into()),
                tool: "test".into(),
                scope_binding: None,
                tool_sha256: None,
                exported_at_unix_ms: 0,
            },
            profile,
            frames: vec![frame],
            history: RawHistoryIndex::default(),
            matrix: None,
            diagnostics: vec![],
        }
    }

    #[test]
    fn empty_profile_export_replays_as_unknown_without_loosing_node_facts() {
        let frame = frame_with_roles();
        let profile = RawProfileDeclaration::empty();
        let (observation, diagnostics) = project_raw_frame(&frame, &profile);
        assert_eq!(diagnostics.direct_children, 4);
        assert_eq!(observation.containers.len(), 4);
        // 空档案：全部直接子节点被保留（先保留、后分类），但没有角色证据。
        assert!(observation
            .containers
            .iter()
            .all(|container| container.kind == ListChildKind::Unknown));
        assert!(classify_content_tail(&observation)
            .proven_fingerprints()
            .is_none());
        assert!(diagnostics
            .reasons
            .contains(&"profile_empty_or_unregistered"));
    }

    #[test]
    fn registered_profile_projects_a_proven_tail_and_aligns_uniquely() {
        let frame = frame_with_roles();
        let profile = registered_profile();
        let (observation, diagnostics) = project_raw_frame(&frame, &profile);
        assert_eq!(diagnostics.direct_children, 4);
        let verdict = classify_content_tail(&observation);
        let fingerprints = verdict
            .proven_fingerprints()
            .expect("合成已登记档案应能证明连续尾段")
            .to_vec();

        let mut index = RawHistoryIndex::default();
        index.records.push(history_record(
            "A",
            &[
                (ContentRole::User, "ffffffffffff"),
                (ContentRole::User, "000000000001"),
                (ContentRole::Assistant, "000000000002"),
                (ContentRole::User, "000000000003"),
                (ContentRole::Assistant, "000000000004"),
            ],
        ));
        index
            .records
            .push(history_record("B", &[(ContentRole::User, "eeeeeeeeeeee")]));
        let generation = generation_of(&index.records[0]);
        let alignment = align_raw_history(&fingerprints, &index, Some("A"), Some(&generation));
        assert_eq!(
            alignment,
            RawAlignmentVerdict::Matched {
                target_alias: "A".into()
            }
        );
        // 反目标：把 B 当目标必须被拒绝（不是尾部）。
        assert_eq!(
            align_raw_history(
                &fingerprints,
                &index,
                Some("B"),
                Some(&generation_of(&index.records[1]))
            ),
            RawAlignmentVerdict::NotTail
        );
    }

    #[test]
    fn unreadable_third_thread_or_same_tail_rejects_alignment() {
        let frame = frame_with_roles();
        let (observation, _) = project_raw_frame(&frame, &registered_profile());
        let fingerprints = classify_content_tail(&observation)
            .proven_fingerprints()
            .expect("应证明")
            .to_vec();
        let mut index = RawHistoryIndex::default();
        index.records.push(history_record(
            "A",
            &[
                (ContentRole::User, "000000000001"),
                (ContentRole::Assistant, "000000000002"),
                (ContentRole::User, "000000000003"),
                (ContentRole::Assistant, "000000000004"),
            ],
        ));
        let generation = generation_of(&index.records[0]);
        // 第三线程读不出 → 不能排除，必须拒绝。
        index.records.push(RawHistoryRecord {
            alias: "C".into(),
            messages: vec![],
            complete: false,
            generation: RawFormalGeneration::default(),
        });
        assert_eq!(
            align_raw_history(&fingerprints, &index, Some("A"), Some(&generation)),
            RawAlignmentVerdict::CompetitorUnverifiable { alias: "C".into() }
        );
        // 第三线程完整但含同一尾段 → 可能匹配，同样拒绝。
        index.records[1] = history_record(
            "C",
            &[
                (ContentRole::User, "000000000001"),
                (ContentRole::Assistant, "000000000002"),
                (ContentRole::User, "000000000003"),
                (ContentRole::Assistant, "000000000004"),
            ],
        );
        assert_eq!(
            align_raw_history(&fingerprints, &index, Some("A"), Some(&generation)),
            RawAlignmentVerdict::CompetitorPossibleMatch { alias: "C".into() }
        );
        // 同名线程复现同一段两次 → 目标自身歧义。
        let mut duplicated = history_record(
            "A",
            &[
                (ContentRole::User, "000000000001"),
                (ContentRole::Assistant, "000000000002"),
                (ContentRole::User, "000000000003"),
                (ContentRole::Assistant, "000000000004"),
                (ContentRole::User, "000000000001"),
                (ContentRole::Assistant, "000000000002"),
                (ContentRole::User, "000000000003"),
                (ContentRole::Assistant, "000000000004"),
            ],
        );
        duplicated.generation.record_count = 9;
        let ambiguous_generation = generation_of(&duplicated);
        let mut single = RawHistoryIndex::default();
        single.records.push(duplicated);
        assert_eq!(
            align_raw_history(
                &fingerprints,
                &single,
                Some("A"),
                Some(&ambiguous_generation)
            ),
            RawAlignmentVerdict::AmbiguousTail
        );
    }

    #[test]
    fn placeholder_between_messages_is_a_mid_gap_not_a_message() {
        let mut frame = frame_with_roles();
        // 在第二条与第三条消息之间插入"无正文占位"。
        frame
            .nodes
            .insert(3, node("gap", Some("n0"), 1, None, None));
        // 重新编号后续兄弟序号，保持严格递增。
        let mut order = 0u32;
        for node in frame.nodes.iter_mut().skip(1) {
            node.order = order;
            order += 1;
        }
        let (observation, _) = project_raw_frame(&frame, &registered_profile());
        assert!(observation
            .containers
            .iter()
            .any(|container| container.kind == ListChildKind::Gap));
        assert_eq!(
            classify_content_tail(&observation),
            ContentTailVerdict::MidGap
        );
    }

    #[test]
    fn text_anchor_inside_body_is_rejected_as_fake_role() {
        let mut frame = frame_with_roles();
        for node in frame.nodes.iter_mut().skip(1) {
            node.class_tokens.clear();
            node.text_anchor = Some(TextAnchorKind::User);
        }
        let (observation, _) = project_raw_frame(&frame, &RawProfileDeclaration::empty());
        assert_eq!(
            classify_content_tail(&observation),
            ContentTailVerdict::RoleFromTextRejected
        );
    }

    #[test]
    fn scroll_away_from_bottom_or_messages_below_are_not_tail() {
        let mut frame = frame_with_roles();
        frame.scroll = Some(RawScrollObservation {
            container_id: "n0".into(),
            vertical_percent: Some(40),
            at_end: Some(false),
        });
        let (observation, _) = project_raw_frame(&frame, &registered_profile());
        assert_eq!(
            classify_content_tail(&observation),
            ContentTailVerdict::NotTail
        );

        // 视口上方有屏外旧消息：不否决最新尾段。
        let mut frame = frame_with_roles();
        let mut old = node("old", Some("n0"), 0, Some("999999999999"), None);
        old.offscreen = Some(true);
        old.class_tokens = vec!["synthetic-user-turn".into()];
        old.is_text_control = true;
        frame.nodes.insert(1, old);
        let mut order = 0u32;
        for node in frame.nodes.iter_mut().skip(1) {
            node.order = order;
            order += 1;
        }
        let (observation, _) = project_raw_frame(&frame, &registered_profile());
        let verdict = classify_content_tail(&observation);
        assert!(
            verdict.proven_fingerprints().is_some(),
            "屏外旧消息不应否决最新尾段，实际 {verdict:?}"
        );
    }

    #[test]
    fn bundle_round_trip_and_refusals_are_explicit() {
        let frame = frame_with_roles();
        let payload = serde_json::to_string(&bundle(frame.clone(), registered_profile())).unwrap();
        let parsed = parse_raw_frame_bundle(&payload).expect("合法样例应解析");
        assert_eq!(parsed.frames.len(), 1);
        assert_eq!(parsed.version, version_check());

        // 未知 schema / 版本 / 超大输入 / 非 ASCII 摘要 / 断裂父指针。
        let mut bad = bundle(frame.clone(), RawProfileDeclaration::empty());
        bad.schema = "other.schema".into();
        assert_eq!(
            parse_raw_frame_bundle(&serde_json::to_string(&bad).unwrap())
                .unwrap_err()
                .code(),
            "raw_frame_unknown_schema"
        );
        let mut bad = bundle(frame.clone(), RawProfileDeclaration::empty());
        bad.version = RAW_FRAME_VERSION + 1;
        assert_eq!(
            parse_raw_frame_bundle(&serde_json::to_string(&bad).unwrap())
                .unwrap_err()
                .code(),
            "raw_frame_unsupported_version"
        );
        let huge = "x".repeat(MAX_RAW_FRAME_BYTES + 1);
        assert_eq!(
            parse_raw_frame_bundle(&huge).unwrap_err().code(),
            "raw_frame_too_large"
        );
        let mut bad = bundle(frame.clone(), RawProfileDeclaration::empty());
        bad.frames[0].nodes[1].body_digest = Some("中文摘要".into());
        assert_eq!(
            parse_raw_frame_bundle(&serde_json::to_string(&bad).unwrap())
                .unwrap_err()
                .code(),
            "raw_frame_invalid_digest"
        );
        let mut bad = bundle(frame, RawProfileDeclaration::empty());
        bad.frames[0].nodes[2].parent = Some("nope".into());
        assert_eq!(
            parse_raw_frame_bundle(&serde_json::to_string(&bad).unwrap())
                .unwrap_err()
                .code(),
            "raw_frame_broken_parent"
        );
        assert_eq!(
            parse_raw_frame_bundle("not json").unwrap_err().code(),
            "raw_frame_invalid_json"
        );
    }

    #[test]
    fn duplicate_frame_alias_is_refused_before_projection() {
        let mut second = frame_with_roles();
        second.seq = 2;
        let mut duplicated = bundle(frame_with_roles(), registered_profile());
        duplicated.frames.push(second);
        let payload = serde_json::to_string(&duplicated).unwrap();
        assert_eq!(
            parse_raw_frame_bundle(&payload),
            Err(RawFrameRefusal::DuplicateFrameAlias { alias: "f1".into() })
        );
        // 稳定码也是调用方实际看到的形状。
        assert_eq!(
            parse_raw_frame_bundle(&payload).unwrap_err().code(),
            "raw_frame_duplicate_alias"
        );
    }

    #[test]
    fn scope_binding_digest_is_domain_separated_and_order_sensitive() {
        let threads = ["a".repeat(36), "b".repeat(36)];
        let digest = scope_binding_digest(&threads);
        assert!(is_safe_sha256_hex(&digest));
        // 字节域固定：域前缀 + A + NUL + B（无尾随字节）。
        let mut expected = b"tuvis/uia-scope-binding/v1\0".to_vec();
        expected.extend_from_slice(threads[0].as_bytes());
        expected.push(0);
        expected.extend_from_slice(threads[1].as_bytes());
        assert_eq!(digest, sha256_hex(&expected));
        // 交换 A/B 必须是不同摘要：顺序就是绑定语义。
        let swapped = scope_binding_digest(&[threads[1].clone(), threads[0].clone()]);
        assert_ne!(digest, swapped);
    }

    #[test]
    fn capture_binding_fields_are_optional_for_old_samples_but_validated_when_present() {
        let payload =
            serde_json::to_value(bundle(frame_with_roles(), registered_profile())).unwrap();
        // 旧样例：整份 JSON 完全没有三个新字段，必须仍能反序列化。
        let mut old = payload.clone();
        old["capture"]
            .as_object_mut()
            .unwrap()
            .remove("scope_binding");
        old["capture"]
            .as_object_mut()
            .unwrap()
            .remove("tool_sha256");
        old["frames"][0]
            .as_object_mut()
            .unwrap()
            .remove("captured_at_unix_ms");
        let parsed = parse_raw_frame_bundle(&old.to_string()).expect("旧样例必须仍可解析");
        assert!(parsed.capture.scope_binding.is_none());
        assert!(parsed.capture.tool_sha256.is_none());
        assert!(parsed.frames[0].captured_at_unix_ms.is_none());

        // 合法 Some 值通过。
        let mut good = payload.clone();
        good["capture"]["scope_binding"] = serde_json::json!("a".repeat(64));
        good["capture"]["tool_sha256"] = serde_json::json!("b".repeat(64));
        good["frames"][0]["captured_at_unix_ms"] = serde_json::json!(1_760_000_000_000i64);
        parse_raw_frame_bundle(&good.to_string()).expect("合法 Some 值应解析");

        // 非法值必须拒绝（不做静默丢弃）。
        let mut bad = payload.clone();
        bad["capture"]["scope_binding"] = serde_json::json!("zz");
        assert_eq!(
            parse_raw_frame_bundle(&bad.to_string()).unwrap_err().code(),
            "raw_frame_invalid_capture"
        );
        let mut bad = payload.clone();
        bad["capture"]["tool_sha256"] = serde_json::json!("A".repeat(64));
        assert_eq!(
            parse_raw_frame_bundle(&bad.to_string()).unwrap_err().code(),
            "raw_frame_invalid_capture"
        );
        for captured_at in [0i64, -1] {
            let mut bad = payload.clone();
            bad["frames"][0]["captured_at_unix_ms"] = serde_json::json!(captured_at);
            assert_eq!(
                parse_raw_frame_bundle(&bad.to_string()).unwrap_err().code(),
                "raw_frame_invalid_capture"
            );
        }
    }

    fn version_check() -> u32 {
        RAW_FRAME_VERSION
    }

    #[test]
    fn registered_profile_requires_every_field_not_just_booleans() {
        let mut profile = registered_profile();
        assert!(profile.is_usable());
        assert!(profile.applies_to(Some("OpenAI.Codex_2p2nqsd0c76g0"), Some("26.1120.6357.0")));
        // 只改回放版本：不可用。
        profile.replay_version = 0;
        assert!(!profile.is_usable());
        profile.replay_version = RAW_FRAME_VERSION;
        // 只改样本摘要：不可用。
        profile.sample_digest = Some("zzzzzzzzzzzz".into());
        assert!(!profile.is_usable());
        profile.sample_digest = Some("0123456789ab".into());
        // 精确版本不同：不适用。
        assert!(!profile.applies_to(Some("OpenAI.Codex_2p2nqsd0c76g0"), Some("26.1120.7000.0")));
        // 标记 token 不安全：不可用。
        profile.role_markers[0].token = "C:\\Users\\x".into();
        assert!(!profile.is_usable());
    }

    #[test]
    fn expected_scope_digest_is_optional_but_validated_and_outside_rule_digest() {
        let mut profile = registered_profile();
        // 旧样例：缺字段（None）仍可解析，且不参与规则摘要。
        let rule_digest = profile.compute_rule_digest();
        let payload = serde_json::to_value(&profile).unwrap();
        let mut old = payload.clone();
        old.as_object_mut().unwrap().remove("expected_scope_digest");
        let parsed = parse_profile_declaration(&old.to_string()).expect("旧样例必须仍可解析");
        assert!(parsed.expected_scope_digest.is_none());

        // 合法 64 hex：可解析、原样保留；规则摘要不变（范围绑定不是规则）。
        profile.expected_scope_digest = Some("c".repeat(64));
        let good = serde_json::to_string(&profile).unwrap();
        let parsed = parse_profile_declaration(&good).expect("合法范围绑定应解析");
        assert_eq!(parsed.expected_scope_digest, Some("c".repeat(64)));
        assert_eq!(parsed.compute_rule_digest(), rule_digest);

        // 非法值：长度不对 / 含非 hex 字符都必须拒绝。
        for bad_value in ["zz".to_string(), "A".repeat(64)] {
            let mut bad = profile.clone();
            bad.expected_scope_digest = Some(bad_value);
            assert_eq!(
                parse_profile_declaration(&serde_json::to_string(&bad).unwrap())
                    .unwrap_err()
                    .code(),
                "raw_frame_invalid_profile"
            );
        }
    }

    #[test]
    fn marker_candidates_are_reported_only_with_consistent_anchor_evidence() {
        let frame = frame_with_roles();
        // 给每个容器补上正文锚候选（导出侧真实会保留这个诊断事实）。
        let mut frame = frame;
        for (index, node) in frame.nodes.iter_mut().enumerate().skip(1) {
            if node.class_tokens.first().map(String::as_str) == Some("synthetic-user-turn") {
                node.text_anchor = Some(TextAnchorKind::User);
            } else {
                let _ = index;
                node.text_anchor = Some(TextAnchorKind::Assistant);
            }
        }
        let (_, diagnostics) = project_raw_frame(&frame, &RawProfileDeclaration::empty());
        let tokens: Vec<&str> = diagnostics
            .marker_candidates
            .iter()
            .map(|candidate| candidate.token.as_str())
            .collect();
        assert!(tokens.contains(&"synthetic-user-turn"));
        assert!(tokens.contains(&"synthetic-assistant-turn"));
        assert!(diagnostics
            .marker_candidates
            .iter()
            .all(|candidate| candidate.conflicts == 0));
    }

    #[test]
    fn ui_variant_gate_keeps_old_frame_and_old_profile_behavior() {
        // 旧档案（None）的规则摘要锁死：算法只在 ui_variant=Some 时追加域。
        let profile = registered_profile();
        assert_eq!(
            profile.compute_rule_digest(),
            "79816d6c86775fd3ab5372596abc40bfb1e20a136dbf3632407598fbbf4b28b0"
        );
        let mut locked = profile.clone();
        locked.expected_scope_origin = Some(RawScopeRootOrigin::ComposerAncestor);
        let ancestor_digest = locked.compute_rule_digest();
        assert_ne!(ancestor_digest, profile.compute_rule_digest());
        locked.expected_scope_origin = Some(RawScopeRootOrigin::ComposerSiblingLca);
        assert_ne!(ancestor_digest, locked.compute_rule_digest());
        // None 档案序列化不写字段（旧 JSON 形状不变）。
        let json = serde_json::to_string(&profile).unwrap();
        assert!(!json.contains("ui_variant"));
        // 声明变体后摘要变化，并参与 `rule_digest` 校验。
        let mut codex = profile.clone();
        codex.ui_variant = Some(RawUiVariant::Codex);
        let codex_digest = codex.compute_rule_digest();
        assert_eq!(
            codex_digest,
            "2ce6dd316317e523e9e2db5a82d1a3932bee8b77305d8e18ca7cf9f1b54df7b9"
        );
        assert_ne!(codex_digest, profile.compute_rule_digest());
        codex.rule_digest = Some(codex_digest);
        validate_profile_declaration(&codex).expect("变体声明参与摘要后应一致");
        // serde 稳定码（与 `code()` 同口径）。
        assert_eq!(
            serde_json::to_string(&RawUiVariant::ChatGpt).unwrap(),
            "\"chat_gpt\""
        );
        assert_eq!(RawUiVariant::ChatGpt.code(), "chat_gpt");
        assert_eq!(
            serde_json::to_string(&RawScopeRootOrigin::ComposerSiblingLca).unwrap(),
            "\"composer_sibling_lca\""
        );
        assert!(RawUiVariant::ChatGpt.matches_scope_origin(None));
        assert!(
            RawUiVariant::ChatGpt.matches_scope_origin(Some(RawScopeRootOrigin::ComposerAncestor))
        );
        assert!(!RawUiVariant::ChatGpt
            .matches_scope_origin(Some(RawScopeRootOrigin::ComposerSiblingLca)));
        assert!(
            RawUiVariant::Codex.matches_scope_origin(Some(RawScopeRootOrigin::ComposerSiblingLca))
        );
        assert!(!RawUiVariant::Codex.matches_scope_origin(None));

        // 旧帧 + 旧档案：原判据不变。
        let (observation, diagnostics) = project_raw_frame(&frame_with_roles(), &profile);
        assert!(classify_content_tail(&observation)
            .proven_fingerprints()
            .is_some());
        assert!(!diagnostics.reasons.contains(&"ui_variant_mismatch"));

        // Codex 来源帧 + 旧档案：变体不匹配 → 不可用 observation。
        let mut codex_frame = frame_with_roles();
        codex_frame.scope_root_origin = Some(RawScopeRootOrigin::ComposerSiblingLca);
        let (observation, diagnostics) = project_raw_frame(&codex_frame, &profile);
        assert!(observation.containers.is_empty());
        assert!(observation.list_container_id.is_none());
        assert_eq!(observation.boundary.scroll_at_end, None);
        assert!(classify_content_tail(&observation)
            .proven_fingerprints()
            .is_none());
        assert!(diagnostics.reasons.contains(&"ui_variant_mismatch"));

        // 同一帧 + Codex 档案：门禁放行，投影与旧路径一致。
        let (observation, diagnostics) = project_raw_frame(&codex_frame, &codex);
        assert!(!diagnostics.reasons.contains(&"ui_variant_mismatch"));
        assert_eq!(diagnostics.direct_children, 4);
        assert!(classify_content_tail(&observation)
            .proven_fingerprints()
            .is_some());
    }

    #[test]
    fn conflicting_profile_markers_are_refused() {
        // 同一 (attribute, token, layer) 被登记成两种角色：拒绝。
        let mut conflicting_role = registered_profile();
        conflicting_role.role_markers.push(RawRoleMarker {
            attribute: RawMarkerAttribute::ClassToken,
            token: "synthetic-user-turn".into(),
            role: ContentRole::Assistant,
            layer: Some(RAW_MARKER_LAYER_LIST_CHILD.into()),
        });
        let refusal = validate_profile_declaration(&conflicting_role).unwrap_err();
        assert_eq!(refusal.code(), "raw_frame_invalid_profile");
        assert_eq!(refusal.detail(), "conflicting_profile_markers");

        // 同一 token 同时登记为角色与装饰：拒绝。
        let mut conflicting_category = registered_profile();
        conflicting_category
            .decoration_markers
            .push(RawDecorationMarker {
                attribute: RawMarkerAttribute::ClassToken,
                token: "synthetic-user-turn".into(),
                layer: Some(RAW_MARKER_LAYER_LIST_CHILD.into()),
            });
        assert_eq!(
            validate_profile_declaration(&conflicting_category)
                .unwrap_err()
                .detail(),
            "conflicting_profile_markers"
        );

        // 同类别同角色重复登记不算冲突（不改变既有档案语义）。
        let mut duplicated = registered_profile();
        let duplicate = duplicated.role_markers[0].clone();
        duplicated.role_markers.push(duplicate);
        assert!(validate_profile_declaration(&duplicated).is_ok());
    }

    fn discovery_bundle(frame: RawStructureFrame, record: RawHistoryRecord) -> RawFrameBundle {
        let mut bundle = bundle(frame, RawProfileDeclaration::empty());
        bundle.history.records.push(record);
        bundle
    }

    #[test]
    fn history_marker_discovery_uses_digest_roles_and_ignores_text_anchors() {
        let mut frame = frame_with_roles();
        // 反向锚：若实现偷用 text_anchor，角色会翻转。
        for child in frame.nodes.iter_mut().skip(1) {
            child.text_anchor = Some(TextAnchorKind::Assistant);
        }
        let discovery = discover_markers_from_history(&[discovery_bundle(
            frame,
            history_record(
                "A",
                &[
                    (ContentRole::User, "000000000001"),
                    (ContentRole::Assistant, "000000000002"),
                    (ContentRole::User, "000000000003"),
                    (ContentRole::Assistant, "000000000004"),
                ],
            ),
        )]);
        assert_eq!(discovery.frames.len(), 1);
        assert_eq!(discovery.frames[0].skip_reason, None);
        assert_eq!(discovery.frames[0].direct_children, 4);
        assert_eq!(discovery.frames[0].user_children, 2);
        assert_eq!(discovery.frames[0].assistant_children, 2);
        let user_candidates: Vec<&RawHistoryMarkerCandidate> = discovery
            .role_candidates
            .iter()
            .filter(|candidate| candidate.provisional_role == ContentRole::User)
            .collect();
        assert_eq!(user_candidates.len(), 1);
        assert_eq!(user_candidates[0].token, "synthetic-user-turn");
        assert_eq!(user_candidates[0].hits, 2);
        assert_eq!(user_candidates[0].layer, RAW_MARKER_LAYER_LIST_CHILD);
        assert!(!user_candidates[0].diagnostic_only);
        assert_eq!(user_candidates[0].frames, vec!["f1".to_string()]);
        assert!(discovery.role_candidates.iter().any(|candidate| {
            candidate.token == "synthetic-assistant-turn"
                && candidate.provisional_role == ContentRole::Assistant
                && candidate.hits == 2
        }));
        assert!(discovery.diagnostic_candidates.is_empty());
        // 报告不含正文摘要。
        let json = serde_json::to_string(&discovery).unwrap();
        assert!(!json.contains("000000000001"));
    }

    #[test]
    fn history_marker_discovery_skips_ambiguous_digests_and_reports_depth_one_diagnostics() {
        let mut frame = frame_with_roles();
        // 列表直接子节点自身没有标记：只能靠 depth-1 诊断候选。
        for child in frame.nodes.iter_mut().skip(1) {
            child.class_tokens.clear();
        }
        let target_ids: Vec<String> = frame
            .nodes
            .iter()
            .skip(1)
            .map(|node| node.id.clone())
            .collect();
        let mut next_id = frame.nodes.len();
        for (offset, parent_id) in target_ids.iter().enumerate() {
            let token = if offset % 2 == 0 {
                "depth-user"
            } else {
                "depth-assistant"
            };
            let mut depth_one = node(&format!("n{next_id}"), Some(parent_id), 0, None, None);
            depth_one.class_tokens = vec![token.to_string()];
            frame.nodes.push(depth_one);
            next_id += 1;
        }
        // n1/n3 只命中 User；n2/n4 同摘要双角色（歧义，跳过）。
        let discovery = discover_markers_from_history(&[discovery_bundle(
            frame,
            history_record(
                "A",
                &[
                    (ContentRole::User, "000000000001"),
                    (ContentRole::User, "000000000002"),
                    (ContentRole::Assistant, "000000000002"),
                    (ContentRole::User, "000000000003"),
                    (ContentRole::User, "000000000004"),
                    (ContentRole::Assistant, "000000000004"),
                ],
            ),
        )]);
        assert_eq!(discovery.frames[0].user_children, 2);
        assert_eq!(discovery.frames[0].ambiguous_digest_children, 2);
        assert!(discovery.role_candidates.is_empty());
        assert!(discovery
            .diagnostics
            .contains(&"no_list_child_role_candidates".to_string()));
        assert!(discovery
            .diagnostics
            .contains(&"depth_1_diagnostic_only".to_string()));
        let diagnostic = discovery
            .diagnostic_candidates
            .iter()
            .find(|candidate| candidate.token == "depth-user")
            .expect("depth-1 应给出诊断候选");
        assert_eq!(diagnostic.provisional_role, ContentRole::User);
        assert_eq!(diagnostic.hits, 2);
        assert_eq!(diagnostic.layer, RAW_MARKER_LAYER_DEPTH_ONE);
        assert!(diagnostic.diagnostic_only);
    }
}
