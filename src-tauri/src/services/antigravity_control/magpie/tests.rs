use super::*;

// 每行两端各加一根竖线，仅移除这两个界符，空行和任意数量的空格均原样保留。
fn decode(input: &'static str) -> Vec<Vec<&'static str>> {
    input
        .split_terminator("===\n")
        .map(|frame| {
            frame
                .lines()
                .map(|line| line.strip_prefix('|').unwrap().strip_suffix('|').unwrap())
                .collect()
        })
        .collect()
}

fn fixtures() -> Vec<Vec<&'static str>> {
    // 对 render-01、layout-02、layout-03 的 A/B 依次直接投影，保留每一行及缩进。
    decode(include_str!("ab.txt"))
}

#[test]
fn agy_mp1_bottom_editor_only() {
    let frames = fixtures();
    assert_eq!(frames.len(), 6);
    for (i, expected) in [Observation::Occupied, Observation::Unknown]
        .into_iter()
        .enumerate()
    {
        assert_eq!(frames[i][0], "ready");
        assert_eq!(classify(Sample::Frame(&frames[i][1..])), expected);
    }
}

#[test]
fn agy_mp1_timeouts_are_not_layout_mismatches() {
    for f in &fixtures()[2..] {
        assert_eq!(f, &["timeout"]);
        assert_eq!(classify(Sample::Timeout), Observation::Timeout);
    }
    assert_eq!(classify(Sample::Cold), Observation::Cold);
    assert_eq!(classify(Sample::Denied), Observation::Denied);
    assert_eq!(classify(Sample::Unavailable), Observation::Unavailable);
}

#[test]
fn agy_mp1_unknown_layout_cannot_borrow_history() {
    let frames = fixtures();
    let frame = &frames[1][1..];
    for (idx, row) in [
        (16, ""),
        (17, "> "),
        (17, ">   "),
        (17, "❯"),
        (18, "wrap"),
        (19, ""),
        (20, "menu"),
        (3, ""),
    ] {
        let mut rows = frame.to_vec();
        rows[idx] = row;
        assert_eq!(classify(Sample::Frame(&rows)), Observation::Unknown);
    }
    for end in 0..20 {
        assert_eq!(classify(Sample::Frame(&frame[..end])), Observation::Unknown);
    }
}

#[test]
fn agy_mp1_screen_never_proves_empty_or_targeted() {
    let frames = fixtures();
    assert_eq!(
        classify(Sample::Frame(&frames[0][1..])).block(),
        Blocked::Occupied
    );
    assert_eq!(
        classify(Sample::Frame(&frames[1][1..])).block(),
        Blocked::Unknown
    );
}

use synthetic::{Editor, Fault::*};
use Outcome::*;

#[test]
fn agy_mp1_exact_once_after_dynamic_checks() {
    let mut e = Editor {
        echo_delay: 2,
        consume_delay: 1,
        record_delay: 2,
        ..Default::default()
    };
    assert_eq!(e.send_once("请回复 OK"), Observed);
    assert_eq!(e.counts(), (1, 1));
    assert_eq!(e.send_once("hello"), AlreadyClaimed);
    assert_eq!(e.counts(), (1, 1));
}

#[test]
fn agy_mp1_refuse_commands_controls_and_unbounded_text() {
    for body in [
        "",
        " ",
        " x",
        "x ",
        "/new",
        "!run",
        "x\ny",
        "x\t",
        "x\u{1b}",
        "x\u{200b}",
        "[mobile other] x",
        "@file",
        &"a".repeat(65),
    ] {
        let mut e = Editor::default();
        assert_eq!(e.send_once(body), NotSent(Blocked::InvalidText));
        assert_eq!(e.counts(), (0, 0));
    }
}

#[test]
fn agy_mp1_refuse_before_any_edit() {
    for (fault, reason) in [
        (Occupied, Blocked::Occupied),
        (NoTarget, Blocked::Unavailable),
        (Compose, Blocked::Unknown),
        (SwitchBeforeFill, Blocked::Changed),
    ] {
        let mut e = Editor {
            fault: Some(fault),
            ..Default::default()
        };
        assert_eq!(e.send_once("hello"), NotSent(reason));
        assert_eq!(e.counts(), (0, 0));
    }
}

#[test]
fn agy_mp1_never_submit_after_partial_or_changed_editor() {
    for (fault, reason) in [
        (Partial, Blocked::Mismatch),
        (EditBeforeSubmit, Blocked::Mismatch),
        (SwitchBeforeSubmit, Blocked::Changed),
        (Revoked, Blocked::Denied),
        (FillLost, Blocked::Timeout),
    ] {
        let mut e = Editor {
            fault: Some(fault),
            ..Default::default()
        };
        assert_eq!(e.send_once("hello"), DraftPossible(reason));
        assert_eq!(e.send_once("hello"), AlreadyClaimed);
        assert_eq!(e.counts(), (1, 0));
    }
}

#[test]
fn agy_mp1_formal_evidence_must_be_unique_and_bound() {
    for (fault, reason) in [
        (SubmitLost, Blocked::Timeout),
        (SwitchedAfterSubmit, Blocked::Changed),
        (Conflict, Blocked::Conflict),
        (Different, Blocked::Mismatch),
        (Replaced, Blocked::Changed),
    ] {
        let mut e = Editor {
            fault: Some(fault),
            ..Default::default()
        };
        assert_eq!(e.send_once("hello"), SubmissionPossible(reason));
        assert_eq!(e.send_once("hello"), AlreadyClaimed);
        assert_eq!(e.counts(), (1, 1));
    }
}

#[test]
fn agy_mp1_read_budgets_never_repeat_a_write() {
    for (echo_delay, consume_delay, record_delay) in
        [(usize::MAX, 0, 0), (0, usize::MAX, 0), (0, 0, usize::MAX)]
    {
        let mut e = Editor {
            echo_delay,
            consume_delay,
            record_delay,
            ..Default::default()
        };
        let outcome = e.send_once("hello");
        if echo_delay > 0 {
            assert_eq!(outcome, DraftPossible(Blocked::Timeout));
            assert_eq!(e.counts(), (1, 0));
        } else {
            assert_eq!(outcome, SubmissionPossible(Blocked::Timeout));
            assert_eq!(e.counts(), (1, 1));
        }
    }
}

#[test]
fn agy_mp1_layout_is_relative_and_preserves_whitespace() {
    let frames = fixtures();
    let mut rows = frames[1][1..].to_vec();
    rows.truncate(20);
    rows[16] = "──────────────────────────────────────";
    rows[18] = rows[16];
    rows[19] = "? for shortcuts    magpie/synthetic";
    rows.insert(8, "history");
    assert_eq!(classify(Sample::Frame(&rows)), Observation::EmptyCandidate);
    rows[18] = "> arbitrary local draft";
    assert_eq!(classify(Sample::Frame(&rows)), Observation::Occupied);
    rows[18] = ">    ";
    assert_eq!(classify(Sample::Frame(&rows)), Observation::Unknown);
    rows[18] = ">";
    rows.extend_from_within(17..21);
    assert_eq!(classify(Sample::Frame(&rows)), Observation::Unknown);
}

impl Default for Editor {
    fn default() -> Self {
        Self::new(Binding::synthetic(1))
    }
}

impl Editor {
    fn send_once(&mut self, body: &str) -> Outcome {
        let fault = self.fault;
        let mut delay = self.record_delay;
        let binding = self.live;
        self.execute(
            Action::synthetic(binding, 1, "test"),
            body,
            |action, text| {
                assert!(action.matches(binding, 1));
                assert!(text == body);
                if delay > 0 {
                    delay -= 1;
                    return Record::Pending;
                }
                match fault {
                    Some(Conflict) => Record::Conflict,
                    Some(Different) => Record::Mismatch,
                    Some(Replaced) => Record::Replaced,
                    _ => Record::UniqueMatch,
                }
            },
        )
    }
}

#[test]
fn agy_mp1_same_editor_new_turn_needs_new_binding() {
    let first = Binding::synthetic(1);
    let mut e = Editor::new(first);
    assert_eq!(e.send_once("first"), Observed);
    assert!(!e.advance(first));
    let next = first.next_turn(2, 2);
    assert!(e.advance(next));
    assert_eq!(
        e.execute(
            Action::synthetic(first, 1, "test"),
            "again",
            |_, _| panic!()
        ),
        AlreadyClaimed
    );
    assert_eq!(
        e.execute(
            Action::synthetic(first, 2, "test"),
            "again",
            |_, _| panic!()
        ),
        NotSent(Blocked::Changed)
    );
    assert_eq!(
        e.execute(
            Action::synthetic(next, 2, "second"),
            "two",
            |action, text| {
                assert!(action.matches(next, 2) && text == "two");
                Record::UniqueMatch
            }
        ),
        Observed
    );
    assert_eq!(e.counts(), (2, 2));
}

#[test]
fn agy_mp1_unknown_submission_cannot_unlock_on_turn_change() {
    let mut editor = Editor::default();
    assert_eq!(
        editor.execute(
            Action::synthetic(editor.live, 1, "test"),
            "sample",
            |_, _| Record::Pending
        ),
        SubmissionPossible(Blocked::Timeout)
    );
    assert!(!editor.advance(editor.live.next_turn(2, 2)));
    assert_eq!(editor.counts(), (1, 1));
}

#[test]
fn agy_mp1_each_binding_component_is_required() {
    let b = Binding::synthetic(1);
    for other in [
        Binding { host: 2, ..b },
        Binding {
            terminal_birth: 2,
            ..b
        },
        Binding {
            process_birth: 2,
            ..b
        },
        Binding { process: 2, ..b },
        Binding { tab: 2, ..b },
        Binding { tty: 2, ..b },
        Binding { editor: 2, ..b },
        Binding { turn: 2, ..b },
        Binding { root: 2, ..b },
        Binding { workspace: 2, ..b },
        Binding { device: 2, ..b },
        Binding { pairing: 2, ..b },
        Binding {
            authorization: 2,
            ..b
        },
        Binding { watermark: 2, ..b },
    ] {
        let mut editor = Editor::new(b);
        assert_eq!(
            editor.execute(
                Action::synthetic(other, 1, "test"),
                "sample",
                |_, _| panic!()
            ),
            NotSent(Blocked::Changed)
        );
        assert_eq!(editor.counts(), (0, 0));
    }
}

fn layout04(index: usize) -> Vec<&'static str> {
    decode(include_str!("ab04.txt")).remove(index)
}
#[test]
fn agy_mp1_layout04_occupied() {
    let obs = classify(Sample::Frame(&layout04(0)));
    assert_eq!(obs, Observation::Occupied);
    assert_eq!(obs.block(), Blocked::Occupied);
}
#[test]
fn agy_mp1_layout04_shortcuts_candidate() {
    let obs = classify(Sample::Frame(&layout04(1)));
    assert_eq!(obs, Observation::EmptyCandidate);
    assert_eq!(obs.block(), Blocked::Unavailable);
}

#[test]
fn agy_mp1_layout04_unknown_footer_and_draft() {
    for (idx, row) in [
        (19, "? other magpie/test"),
        (19, "? for shortcutsmagpie/test"),
        (17, ">  "),
        (17, "assistant: >"),
        (3, "user: Antigravity CLI 1.6.4"),
    ] {
        let mut rows = layout04(1);
        rows[idx] = row;
        assert_eq!(classify(Sample::Frame(&rows)), Observation::Unknown);
    }
}

#[test]
fn agy_mp1_signature_uses_frozen_payload() {
    for (signature, expected) in [(true, "hello [mobile test]"), (false, "hello")] {
        let mut e = Editor::default();
        let action = Action::synthetic(e.live, 1, "test").with_signature(signature);
        assert_eq!(
            e.execute(action, "hello", |_, actual| {
                if actual == expected {
                    Record::UniqueMatch
                } else {
                    Record::Mismatch
                }
            }),
            Observed
        );
        assert_eq!(e.counts(), (1, 1));
    }
}

#[test]
fn agy_mp1_replay_does_not_override_uncertain_receipt() {
    let mut e = Editor {
        fault: Some(SubmitLost),
        ..Default::default()
    };
    assert_eq!(e.send_once("hello"), SubmissionPossible(Blocked::Timeout));
    assert_eq!(e.send_once("hello"), AlreadyClaimed);
    assert_eq!(e.send_once("/new"), AlreadyClaimed);
    assert_eq!(e.counts(), (1, 1));
}

#[test]
fn agy_mp1_trimmed_single_space_is_not_an_empty_candidate() {
    // mp-pty-catalog-space 的 initial / draft 均留下裸提示符，单空格稿失去快捷提示。
    let frames = decode(include_str!("space.txt"));
    assert_eq!(frames.len(), 2);
    let initial = classify(Sample::Frame(&frames[0]));
    let draft = classify(Sample::Frame(&frames[1]));
    assert_eq!(initial, Observation::EmptyCandidate);
    assert_eq!(initial.block(), Blocked::Unavailable);
    assert_eq!(draft, Observation::Unknown);
    assert_eq!(draft.block(), Blocked::Unknown);
}
