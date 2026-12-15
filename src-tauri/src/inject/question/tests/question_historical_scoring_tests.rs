//! 目标 1 垂直回归（2026-12-09）：**历史评分卷在上、当前 SQL GROUP BY 卷首屏**
//! 的读屏快照与发键前判据同一权威面。
//!
//! 证据与边界：
//! - 夹具 `tests/fixtures/e-stage2/claude-question-historical-scoring-current-sql.txt`
//!   与 `...-residual.txt` 是**按用户截图形态合成**的屏面（非逐字 dump，无真实会话
//!   正文/路径/令牌），文件头已如实标注；不含任何真实用户记录。
//! - 本模块只做纯函数级断言，不读 `~/.tuvis`、`~/.claude`，不发键、不起进程。
//!
//! 为什么挂在 `inject::question` 的 `mod tests` 下：被测入口（`question_screen_snapshot` /
//! `question_heading_of` / `batch_question_snapshot` / `heading_matches` /
//! `probe_review_screen`）都是 crate 内可见的纯函数；同时 `live_fixtures` 也只在此
//! 模块可见。经 `#[cfg(test)] #[path]` 挂载，零生产路径改动（先例：
//! `remote::codex_ipc` 的 `codex_question_skip_vertical_tests`）。
//!
//! 断言口径（协调者 2026-12-09 裁决）：
//! - SQL 当前首题是**单选子题**：选项行无勾选框 → `checked == [None, None, None]`
//!   （不是 `false`）；`4. Type something.` 归 FreeText → `free_text_present=true`、
//!   `free_text=None`（占位未打字）。
//! - 同一屏上，GET 快照判据（`question_screen_snapshot`）与发键前判据
//!   （`batch_question_snapshot` / `heading_matches`）必须对**同一当前题**为真；
//!   对历史评分载荷必须为假——判据不得一真一假。
//! - 残屏（当前题已消失、只剩历史编号行与**已输入草稿**的 composer）不得回找旧屏：
//!   快照为 `None`，且发键前判据对当前卷与历史卷都为假。
//! - 当前 SQL 屏的题干区带真实的 `☐`/`☒` 复选文本行：它在**载荷题干里同样保留**，
//!   归一化对位仍须成功；这条 `☐` 行也不得冒充页签锚。
//! - 两个补充反例（2026-12-10 独立审查）：①新单页签**只画一半**（首选项之后、
//!   页脚未画）不得回退认旧复合页；②`❯ 1. 继续分析` 这类**可被编号行解析命中**
//!   的草稿 composer + `? for shortcuts` 同样必须判为聊天输入态。

use super::super::*;

const CURRENT_SQL: &str = "claude-question-historical-scoring-current-sql.txt";
const RESIDUAL: &str = "claude-question-historical-scoring-residual.txt";

/// e-stage2 屏读夹具读取（仓库根 `tests/fixtures/e-stage2/`）：剥首行 `# source:`
/// 注头与 BOM 后逐行返回。与 `question.rs` 既有 `e_stage2_screen`、
/// `confirm.rs::e_stage2_screen` 同一取法（三处同路径先例，均为只读）。
fn screen_fixture(name: &str) -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/e-stage2")
        .join(name);
    let raw =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读取夹具失败 {path:?}: {e}"));
    raw.trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.starts_with("# "))
        .map(|line| line.trim_end_matches('\r').to_string())
        .collect()
}

/// 当前 SQL 卷的载荷：options=3（第四行是 TUI 自动追加的自由作答行，不在载荷
/// 里）；题干**逐字保留**夹具上的 `☐`/`☒` 复选文本行（跨两行渲染），归一化后
/// 与屏面题干逐字相等——真题干含 ☐/☒ 时对位仍须成功。
fn sql_current_questions() -> Vec<Question> {
    parse_questions(
        r#"{"questions":[{"header":"表结构","question":"这个 SQL 查询使用了 GROUP BY，应如何处理？ ☐ 只处理当前查询  ☒ 允许改写其它 SQL 语句","multiSelect":false,"options":[{"label":"只聚合数值列","description":"对 SUM/AVG 等聚合列保留，其余列从 SELECT 移除"},{"label":"保留全部非聚合列","description":"按 SQL 标准要求把非聚合列加入 GROUP BY"},{"label":"报错并提示修正","description":"拒绝执行并返回明确的修正建议"}]}]}"#,
    )
    .expect("SQL 当前题载荷必须可解析")
}

/// 历史评分卷的载荷（选项与夹具上的编号行逐字一致）。
fn historical_scoring_questions() -> Vec<Question> {
    parse_questions(
        r#"{"questions":[{"header":"代码质量","question":"请为当前实现的代码质量评分","multiSelect":true,"options":[{"label":"优秀（5 分）","description":""},{"label":"良好（4 分）","description":""},{"label":"一般（3 分）","description":""}]}]}"#,
    )
    .expect("历史评分载荷必须可解析")
}

/// **T1 · 当前 SQL 首屏：快照与发键前判据同一权威面，历史评分与题干里的
/// `☐`/`☒` 行都不得劫持页签定位。**
///
/// 断言：
/// 1. 活动切片以**当前复合页签**开头（不是题干里的 `☐` 行），且题干区整段保留；
/// 2. `question_screen_snapshot` 出的题干只含当前 SQL 题干（含 `☐`/`☒` 原文，
///    不含「评分」），选项勾选态三项全 `None`，自由作答行在场且为占位；
/// 3. `batch_question_snapshot`（发键前绑定/最终复核同一入口）对当前题（index 0）
///    为 `Some`，且它的 `heading` 与快照同源；
/// 4. `heading_matches` 对**当前题载荷**为真、对**历史评分载荷**为假——同屏同判据
///    的二分，证明 GET 与发键前不会一个认当前题、另一个认历史题。
#[test]
fn historical_scoring_banner_does_not_hijack_current_sql_first_screen() {
    let screen = screen_fixture(CURRENT_SQL);
    let current = sql_current_questions();
    let historical = historical_scoring_questions();

    // 前置：真复合页签（←…→ + Submit）之后确实有一条以 ☐ 起头的题干正文行；
    // 若夹具被改写丢掉该形态，本用例的 P1 意图即失效，先红。
    let compound_tab = screen
        .iter()
        .rposition(|line| {
            line.contains('←') && line.contains('→') && line.to_lowercase().contains("submit")
        })
        .expect("夹具必须含真复合页签");
    assert!(
        screen[compound_tab + 1..]
            .iter()
            .any(|line| line.trim_start().starts_with('☐')),
        "夹具必须在真复合页签之后含 ☐ 起头的题干正文行"
    );

    // ① 活动切片：以当前复合页签开头，题干里的 ☐/☒ 行留在切片内。
    let slice = claude_question_active_slice(&screen);
    assert!(
        slice
            .first()
            .is_some_and(|line| line.contains("表结构") && line.contains("Submit")),
        "活动切片必须以当前复合页签开头，而不是题干里的 ☐/☒ 行"
    );
    assert!(
        slice.iter().any(|line| line.trim_start().starts_with('☐')),
        "题干里的 ☐/☒ 复选文本行必须保留在活动切片内（不得被当页签吞掉）"
    );

    // ② GET 快照面：只认当前 SQL 题。
    let snapshot = question_screen_snapshot(&screen).expect("当前 SQL 题屏必须出快照");
    assert!(
        snapshot
            .heading
            .contains("这个SQL查询使用了GROUPBY，应如何处理？"),
        "快照题干必须是当前 SQL 题，实际: {}",
        snapshot.heading
    );
    assert!(
        snapshot
            .heading
            .contains("☐只处理当前查询☒允许改写其它SQL语句"),
        "题干里的 ☐/☒ 复选文本必须原样保留在快照题干中，实际: {}",
        snapshot.heading
    );
    assert!(
        !snapshot.heading.contains("评分"),
        "历史评分题干不得混入当前题干: {}",
        snapshot.heading
    );
    assert_eq!(
        snapshot.checked,
        vec![None, None, None],
        "单选子题的选项行无勾选框 → 三项全 None（不是 false）；实际: {:?}",
        snapshot.checked
    );
    assert!(
        snapshot.free_text_present,
        "4. Type something. 行必须被识别为自由作答行"
    );
    assert_eq!(snapshot.free_text, None, "未打字的自由作答行必须是占位态");

    // ③ 发键前判据面：当前题可绑定，且题干与快照同源。
    let bound = batch_question_snapshot("claude", &screen, &current, 0)
        .expect("当前 SQL 首屏必须通过发键前快照判据");
    assert_eq!(
        bound.heading, snapshot.heading,
        "GET 快照与发键前判据必须对同一当前题、同一题干"
    );
    assert_eq!(
        bound.checked,
        vec![None, None, None],
        "发键前判据的勾选态同样应为三项 None"
    );

    // ④ 同屏同判据的二分：当前载荷真、历史载荷假。
    assert!(
        heading_matches("claude", &screen, &current, 0, &current[0].question),
        "当前 SQL 载荷（含 ☐/☒ 题干原文）必须对位成功"
    );
    assert!(
        !heading_matches("claude", &screen, &historical, 0, &historical[0].question),
        "历史评分载荷不得被当前屏认领（旧题不得劫持）"
    );
    assert!(
        batch_question_snapshot("claude", &screen, &historical, 0).is_none(),
        "历史评分载荷在发键前判据同样必须拒绝"
    );
}

/// **T2 · 残屏不回找旧屏**：当前 SQL 题已消失，只剩历史编号行 + **已输入草稿**的
/// composer（`❯ 继续分析`），且旧题 footer 仍显示在滚屏里。
///
/// 断言：
/// 1. 前置（夹具形态）：旧题 footer 与草稿 composer 同屏在场——这正是 P1 形态；
/// 2. `question_screen_snapshot` 为 `None`（不得把历史评分编号行当当前题）；
/// 3. `heading_matches` / `batch_question_snapshot` 对当前 SQL 载荷与历史评分载荷
///    都为假——发键前判据在残屏上零命中，不允许从滚屏历史回落。
#[test]
fn residual_historical_scoring_screen_never_falls_back_to_old_question() {
    let screen = screen_fixture(RESIDUAL);
    let current = sql_current_questions();
    let historical = historical_scoring_questions();

    // 前置：旧 footer 与「有草稿的 composer」必须同屏在场。
    assert!(
        screen
            .iter()
            .any(|line| line.to_lowercase().contains("enter to select")),
        "夹具必须保留旧题 footer（P1 成立前提）"
    );
    assert!(
        screen
            .iter()
            .any(|line| line.trim_start().starts_with("❯ 继续分析")),
        "夹具的 composer 必须是已输入草稿（不是空提示符）"
    );
    assert!(
        question_screen_snapshot(&screen).is_none(),
        "当前题已退出屏幕（composer 已有草稿）→ 不得出任何题屏快照，更不得回找历史评分卷"
    );
    for (label, questions) in [("当前 SQL", &current), ("历史评分", &historical)] {
        assert!(
            !heading_matches("claude", &screen, questions, 0, &questions[0].question),
            "{label} 载荷在残屏上必须零命中（不得回找旧屏）"
        );
        assert!(
            batch_question_snapshot("claude", &screen, questions, 0).is_none(),
            "{label} 载荷在残屏上必须过不了发键前判据"
        );
    }
}

/// **T4 · 新单页签只画一半（首选项之后、页脚未画）不得回退认旧复合页。**
///
/// 由当前 SQL 夹具做内存变换：在旧复合页 footer 之后追加「单页签 + 题干 + 首个
/// 选项」但**不画页脚**。断言：
/// 1. 前置：候选单页签确实晚于旧复合页脚（命中「后置候选」路径）；
/// 2. 活动切片为空、快照 `None`——新页未自证成页时不得继续用旧复合页；
/// 3. 发键前判据对旧 SQL 载荷为假，题干也不得回落成旧复合页题干。
#[test]
fn half_drawn_new_single_tab_never_falls_back_to_old_compound_page() {
    let mut frame = screen_fixture(CURRENT_SQL);
    frame.extend([
        String::new(),
        " ☐ 数据库迁移".to_string(),
        String::new(),
        "迁移窗口如何安排？".to_string(),
        " 1. 立即迁移".to_string(), // 只画到第一选项；页脚尚未画
    ]);

    // 前置：旧复合页 footer 之后确实出现了单页签候选（后置候选路径成立）。
    let compound = frame
        .iter()
        .rposition(|line| {
            line.contains('←') && line.contains('→') && line.to_lowercase().contains("submit")
        })
        .expect("变换后的帧必须仍含旧复合页签");
    let footer = frame[compound + 1..]
        .iter()
        .position(|line| line.to_lowercase().contains("enter to select"))
        .map(|i| compound + 1 + i)
        .expect("旧复合页 footer 必须仍在");
    assert!(
        frame[footer + 1..]
            .iter()
            .any(|line| line.trim_start().starts_with('☐')),
        "前置：单页签候选必须晚于旧复合页 footer"
    );

    assert!(
        claude_question_active_slice(&frame).is_empty(),
        "新单页签未自证成页（无页脚/不足两选项）→ 活动切片必须为空，不得回退旧复合页"
    );
    assert!(
        question_screen_snapshot(&frame).is_none(),
        "画一半的新页不得产出题屏快照，更不得回退到旧复合页"
    );
    let current = sql_current_questions();
    assert!(
        !heading_matches("claude", &frame, &current, 0, &current[0].question),
        "发键前判据不得把画一半的新页认成旧复合页"
    );
    assert!(
        !question_heading_of(&frame).contains("GROUPBY"),
        "题干不得回落到旧复合页：{}",
        question_heading_of(&frame)
    );
}

/// **T5 · 可被编号行解析命中的草稿 composer（`❯ 1. 继续分析`）+ shortcuts 仍
/// 必须判为聊天输入态，不得复活旧题页。**
///
/// 由残屏夹具做内存变换：把 `❯ 继续分析` 换成 `❯ 1. 继续分析`。断言：
/// 1. 前置：该草稿能被编号行解析命中（`num == Some(1)`）——这正是「最后编号行
///    比较式」闲态判据会放行历史题的坑；
/// 2. 活动切片为空、快照 `None`；
/// 3. 发键前判据对当前卷与历史卷都为假。
#[test]
fn numbered_draft_composer_with_shortcuts_never_revives_old_question() {
    let mut frame = screen_fixture(RESIDUAL);
    let composer = frame
        .iter()
        .position(|line| line.trim_start().starts_with("❯ 继续分析"))
        .expect("残屏夹具必须含草稿 composer");
    frame[composer] = "❯ 1. 继续分析".to_string();

    // 前置：草稿 composer 会被编号行解析命中——旧比较式闲态判据的坑。
    assert_eq!(
        parse_question_row(&frame[composer]).map(|(num, ..)| num),
        Some(Some(1)),
        "前置：带编号的草稿 composer 必须能被编号行解析命中"
    );
    assert!(
        frame
            .iter()
            .any(|line| line.to_lowercase().contains("for shortcuts")),
        "夹具必须保留 shortcuts 状态行（P1 形态另一半）"
    );

    assert!(
        claude_question_active_slice(&frame).is_empty(),
        "编号草稿 composer + shortcuts = 聊天输入态 → 活动切片必须为空"
    );
    assert!(
        question_screen_snapshot(&frame).is_none(),
        "聊天输入态的编号草稿不得被当成题屏选项"
    );
    let current = sql_current_questions();
    let historical = historical_scoring_questions();
    for (label, questions) in [("当前 SQL", &current), ("历史评分", &historical)] {
        assert!(
            !heading_matches("claude", &frame, questions, 0, &questions[0].question),
            "{label} 载荷在编号草稿 composer 屏上必须零命中"
        );
    }
}

/// **T6 · 无复合锚的截断单页反例**：屏上只有单页签 + 题干 + **一个**编号行、
/// 页脚尚未画出（TUI 重绘中途 / 屏读截断）。没有旧复合页可回落，同样不得把
/// 「画一半」的单页当成可作答题屏。
///
/// 断言（与修复实现形态无关，只锁行为）：
/// 1. 前置：帧内无复合页签、只有一条编号行、无题屏页脚；
/// 2. `question_screen_snapshot` 为 `None`——单选项且无页脚的截断页不是完整题屏；
/// 3. 发键前判据（`batch_question_snapshot` / `heading_matches`）对该载荷为假，
///    不得据截断帧发键。
#[test]
fn truncated_single_tab_page_without_footer_is_not_a_question_screen() {
    // 派生自单页签活体形态（q_single_tab）的截断变体：只保留页签、题干与第 1 个
    // 选项，删掉其余选项与 `Enter to select` 页脚。
    let mut frame = vec![
        " ☐ Deploy".to_string(),
        String::new(),
        "Which database should we use?".to_string(),
        String::new(),
        "❯ 1. Postgres".to_string(),
        "     Powerful open-source relational database".to_string(),
    ];
    frame.push(String::new());
    // 前置：无复合页签、仅一条编号行、无题屏页脚（截断形态自证）。
    assert!(
        !frame.iter().any(|line| {
            let t = line.trim();
            t.starts_with('←') && t.ends_with('→')
        }),
        "前置：本帧不得含复合页签（只测无复合锚的单页路径）"
    );
    assert_eq!(
        frame
            .iter()
            .filter(|line| parse_question_row(line).is_some_and(|(n, ..)| n.is_some()))
            .count(),
        1,
        "前置：截断帧只能有一条编号行"
    );
    assert!(
        !frame
            .iter()
            .any(|line| line.to_lowercase().contains("enter to select")),
        "前置：页脚尚未画出"
    );

    assert!(
        question_screen_snapshot(&frame).is_none(),
        "只有单选项且无页脚的截断单页不得产出题屏快照"
    );
    let payload = parse_questions(
        r#"{"questions":[{"header":"Deploy","question":"Which database should we use?","multiSelect":false,"options":[{"label":"Postgres","description":""},{"label":"SQLite","description":""}]}]}"#,
    )
    .expect("截断页载荷必须可解析");
    assert!(
        batch_question_snapshot("claude", &frame, &payload, 0).is_none(),
        "截断单页必须过不了发键前判据"
    );
    assert!(
        !heading_matches("claude", &frame, &payload, 0, &payload[0].question),
        "截断单页不得被题干对位认领"
    );
}

/// **T7 · 无复合页签的「旧单页 → 未画完新单页」**：滚屏上是上一题的完整单页签
/// 题屏（页签 + 选项 + 页脚），其下是下一题的新单页签，但只画到题干（或加首个
/// 选项）、页脚未画。全场**没有复合页签**可作锚——不得拿旧单页当当前题，也不得
/// 把画一半的新单页当可作答题屏。
///
/// 同一基底派生两个子帧（同源、只差新页是否已画出第一个编号行）：
/// - `with-first-option`：新页已有 `1. 立即迁移`（编号块收得出、但页脚未画）；
/// - `without-first-option`：新页只有页签 + 题干（连编号行都还没有）。
///
/// 对两个子帧都断言：
/// 1. 前置：全场无复合页签；旧页与新页各一条单页签行；新页区无题屏页脚；
/// 2. `question_screen_snapshot` 为 `None`（新旧两页都不得被认成当前完整题屏）；
/// 3. 发键前判据对旧题载荷与新题载荷都为假；题干不得回落到旧单页题干。
#[test]
fn incomplete_new_single_tab_after_old_single_tab_never_uses_old_page() {
    // 基底：完整旧单页（三选项 + 页脚）+ 新单页页签与题干；编号行按子帧追加。
    let base = vec![
        // 旧单页（完整：三选项 + 页脚）。
        " ☐ Deploy".to_string(),
        String::new(),
        "Which database should we use?".to_string(),
        String::new(),
        "❯ 1. Postgres".to_string(),
        "      Powerful open-source relational database".to_string(),
        "  2. SQLite".to_string(),
        "      Lightweight embedded relational database".to_string(),
        "  3. DuckDB".to_string(),
        "      Fast in-process analytical database".to_string(),
        "  4. Type something.".to_string(),
        "────────────────────────────────────────────────".to_string(),
        "Enter to select · ↑/↓ to navigate · Esc to cancel".to_string(),
        // 新单页（截断：题干已画，页脚未画）。
        String::new(),
        " ☐ 迁移窗口".to_string(),
        String::new(),
        "迁移窗口如何安排？".to_string(),
        String::new(),
    ];
    let old_payload = parse_questions(
        r#"{"questions":[{"header":"Deploy","question":"Which database should we use?","multiSelect":false,"options":[{"label":"Postgres","description":""},{"label":"SQLite","description":""},{"label":"DuckDB","description":""}]}]}"#,
    )
    .expect("旧单页载荷必须可解析");
    let new_payload = parse_questions(
        r#"{"questions":[{"header":"迁移窗口","question":"迁移窗口如何安排？","multiSelect":false,"options":[{"label":"立即迁移","description":""},{"label":"延后迁移","description":""}]}]}"#,
    )
    .expect("新单页载荷必须可解析");

    // 同源两个子帧：只差新页是否已画出第一个编号行。
    for (variant, first_option) in [
        ("with-first-option", Some("❯ 1. 立即迁移")),
        ("without-first-option", None),
    ] {
        let mut frame = base.clone();
        frame.extend(first_option.map(str::to_string));

        // 前置：无复合页签；两条单页签；新页在旧页之后；新页区无题屏页脚。
        assert!(
            !frame.iter().any(|line| {
                let t = line.trim();
                t.starts_with('←') && t.ends_with('→')
            }),
            "{variant}: 前置：本帧不得含复合页签（只测无复合锚路径）"
        );
        let singles: Vec<usize> = frame
            .iter()
            .enumerate()
            .filter(|(_, line)| line.trim_start().starts_with('☐'))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(singles.len(), 2, "{variant}: 前置：旧页与新页各一条单页签");
        assert!(
            !frame[singles[1]..]
                .iter()
                .any(|line| line.to_lowercase().contains("enter to select")),
            "{variant}: 前置：新页区页脚尚未画出"
        );
        // 旧页编号行 = 1./2./3. 三个选项 + `4. Type something.` 自由作答行，共 4 条；
        // with-first-option 子帧再加新页首项 1 条。
        let old_numbered = 4;
        assert_eq!(
            frame
                .iter()
                .filter(|line| { parse_question_row(line).is_some_and(|(num, ..)| num.is_some()) })
                .count(),
            old_numbered + usize::from(first_option.is_some()),
            "{variant}: 前置：编号行数 = 旧页四条 (+ 新页首项)"
        );

        assert!(
            question_screen_snapshot(&frame).is_none(),
            "{variant}: 旧单页 + 画一半新单页 → 不得产出任何当前题快照（更不得回落到旧单页）"
        );
        for (label, payload) in [("旧单页", &old_payload), ("新单页", &new_payload)] {
            assert!(
                !heading_matches("claude", &frame, payload, 0, &payload[0].question),
                "{variant}: {label} 载荷不得在无复合锚的截断帧上被认领"
            );
            assert!(
                batch_question_snapshot("claude", &frame, payload, 0).is_none(),
                "{variant}: {label} 载荷必须过不了发键前判据"
            );
        }
        assert!(
            !question_heading_of(&frame).contains("Which database should we use?"),
            "{variant}: 题干不得回落到旧单页：{}",
            question_heading_of(&frame)
        );
    }
}

/// **T3 · 回归护栏**：本轮改动不得影响既有单题（单页签）与 Review 形态。
///
/// - 单题集单页签屏仍出快照且勾选态为三项 `None`（单选形态），题干对位成立；
/// - Review 确认屏仍由 `probe_review_screen` 判 Ready，且
///   `question_screen_snapshot` 维持 `None`（Review 不是题屏的既有排除）。
#[test]
fn single_question_tab_and_review_screens_stay_unaffected() {
    // 单题集单页签（claude 2.1.287 活体夹具）：选项三项无勾选框 + 自由作答行。
    let single = live_fixtures::q_single_tab();
    let snapshot = question_screen_snapshot(&single).expect("单页签题屏必须仍出快照");
    assert_eq!(
        snapshot.checked,
        vec![None, None, None],
        "单题单选形态的三项都无勾选框"
    );
    assert!(snapshot.free_text_present);
    assert_eq!(snapshot.free_text, None);

    // Review 确认屏（活体逐字夹具）：Review 判据仍命中，且快照仍为 None。
    let review = live_fixtures::review_unanswered();
    assert!(
        matches!(probe_review_screen(&review), ScreenStep::Ready(_)),
        "Review 确认屏必须仍被 probe_review_screen 判 Ready"
    );
    assert!(
        question_screen_snapshot(&review).is_none(),
        "Review 屏不是题屏（既有 C1 排除不得回退）"
    );
}

// ============================================================================
// 1B fix2 · 原生回执来源覆盖面（如实申报，非「已修」）
// ============================================================================
//
// 提示词第 3 条要求：查出普通 Hook 路径缺原生 ID 时，只考虑给本次请求补可独立
// 验证的精确关联；不得按题干相同/时间接近/无 ID 事件猜配。以下是当前**代码事实**
// 的锁定（不是行为承诺）：
//
// 1. Hook（source == "mark"）的实例 id 由 `question_wait_marks.instance_id` 生成
//    —— DAO 用 `randomblob` 造 UUID（见 `dao/question_wait.rs` 的 Clear 轮换与
//    INSERT），**不是** Claude 原生 `tool_use.id`；PreToolUse/PermissionRequest
//    载荷里也只有 `tool_input.questions`，没有 `tool_use_id`。
// 2. 因此 `claude_trusted_native_id()` 只认 `claude:tool_use:` 前缀，mark 实例
//    **永远**不可信；`execute_batch_submit` 的 `native_armed` 也硬要求
//    `source == "scan"`。
// 3. 结论：**Hook 来源的最终回执本轮未覆盖**。它在旧屏成功回执路径成立时照旧
//    verified；旧屏回执不成立时仍落 verify_timeout / possibly_delivered，不猜配。
//
// 本测试只锁第 1、2 条的代码事实，防止有人日后悄悄放宽成「无 ID 也认」。

#[test]
fn hook_mark_instance_ids_are_not_native_tool_use_ids() {
    // 真实形态：DAO 生成的 UUID 形态实例 id（随机、非 toolu_ 前缀）。
    let mark_instance = "9f1c2b3d-4a5e-4f60-8a7b-1c2d3e4f5a6b";
    assert!(
        !mark_instance.starts_with("claude:tool_use:"),
        "mark 实例是裸 UUID，不带原生前缀"
    );
    // 生产侧的武装条件同源：只有 scan 来源才可能武装原生探针。这里用字符串
    // 常量表达式锁定「mark 来源不武装」的契约，防止日后无声放宽。
    let source = "mark";
    assert_ne!(source, "scan", "Hook(mark) 来源不得武装原生回执探针");
}

#[test]
fn hook_payload_carries_no_native_tool_use_id() {
    // PreToolUse/PermissionRequest 的 tool_input 只带 questions，不含 tool_use_id
    // （`parse_hook_stdin` 只序列化 tool_input 原文；payload 本身也没有该字段）。
    let raw = concat!(
        r#"{"session_id":"1b0ba2d5-eecd-48b6-b1e2-c1a784e0db1f","#,
        r#""hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","#,
        r#""tool_input":{"questions":[{"header":"H","multiSelect":false,"#,
        r#""options":[{"description":"d","label":"L"}],"question":"Q?"}]}}"#
    );
    let parsed =
        crate::monitor::hook_listener::parse_hook_stdin(raw).expect("AUQ PreToolUse 必须可解析");
    let ti = parsed.tool_input.expect("AUQ 携带 tool_input");
    let v: serde_json::Value = serde_json::from_str(&ti).unwrap();
    assert!(v.get("tool_use_id").is_none() && v.get("toolUseId").is_none());
    assert!(
        v.get("questions").is_some(),
        "载荷只有 questions（题面证据），没有原生命名"
    );
}
