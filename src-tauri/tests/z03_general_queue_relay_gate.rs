//! **z03 / T03（C-3、C00）：通用队列自动接力的「不释放」判据回归。**
//!
//! 本文件只钉住**公开纯判据**（`inject::queue::{natural_terminal_evidence,
//! non_completed_termination_reason}`）——它们是通用终端（Codex/OpenCode 等）自动
//! 接力唯一的终态证据来源。ZCode 本地队列的原前序证据/水位判据在
//! `services::zcode_control::local_queue::{store,service}` 的单元测试里，本文件
//! 不复制那套实现，也不触碰任何真实账本。
//!
//! 纪律来源：D24「只派 FIFO 一条、等该条发起的回合自然结束」；Stop/失败/取消/
//! 审批/问答/断线/另一个回合成功/旧快照一律不得作为后继派发凭据。通用终端没有
//! 宿主级回合 id，因此这里把「什么算自然成功、什么只是颜色变绿」逐格钉死：
//! `Idle`/`Finished` 只承载监控颜色，**只有** `TurnTermination::Completed` 才能
//! 证明同一回合自然结束。

use multi_agents_manager_lib::inject::queue::{
    natural_terminal_evidence, non_completed_termination_reason, NaturalTerminal,
};
use multi_agents_manager_lib::session::{SessionStatus, TurnTermination};

/// 自然完成（唯一允许自动接力）：完成态 + 明确「同一回合自然结束」+ 无对话框。
#[test]
fn z03_natural_completion_is_the_only_auto_relay_evidence() {
    for status in [SessionStatus::Idle, SessionStatus::Finished] {
        assert_eq!(
            natural_terminal_evidence(&status, Some(false), TurnTermination::Completed),
            NaturalTerminal::NaturalComplete,
            "{status:?} + Completed + 无对话框 = 可接力"
        );
        assert!(
            natural_terminal_evidence(&status, Some(false), TurnTermination::Completed)
                .allows_auto_relay()
        );
        // 屏读不可用（None）是「无法判定」，不是「无对话框」：明确完成态 +
        // Completed 仍必须**屏读成功且确认无对话框**才可接力。与 `inject::queue`
        // 的 R03 单测（`waiting_is_not_natural_terminal`）同口径；无读屏能力的
        // 平台因此不会自动接力（既有边界，如实钉住，不在这里放宽）。
        assert_eq!(
            natural_terminal_evidence(&status, None, TurnTermination::Completed),
            NaturalTerminal::Undeterminable,
            "{status:?} + 读屏失败 = 证据不足，不得自动接力"
        );
        // 屏读确认对话框在场：即使是完成色也不得接力（会打字进对话框）。
        assert_eq!(
            natural_terminal_evidence(&status, Some(true), TurnTermination::Completed),
            NaturalTerminal::WaitingForUser
        );
        assert!(
            !natural_terminal_evidence(&status, Some(true), TurnTermination::Completed)
                .allows_auto_relay()
        );
    }
}

/// Stop / 失败 / 会话终结 / 无证据：颜色可以变绿，但证明不了自然结束 → 不释放。
#[test]
fn z03_stop_failure_cancel_and_unknown_never_release() {
    for status in [SessionStatus::Idle, SessionStatus::Finished] {
        for termination in [
            TurnTermination::Aborted,
            TurnTermination::Failed,
            TurnTermination::SessionEnded,
            TurnTermination::Unknown,
        ] {
            let evidence = natural_terminal_evidence(&status, Some(false), termination);
            assert_eq!(
                evidence,
                NaturalTerminal::Undeterminable,
                "{status:?} + {termination:?} 不得当作自然终态"
            );
            assert!(!evidence.allows_auto_relay());
            assert!(non_completed_termination_reason(termination).is_some());
        }
    }
    assert_eq!(
        non_completed_termination_reason(TurnTermination::Completed),
        None
    );
}

/// 运行中三态与 `Waiting`（无对话框证据）都不释放；`Waiting` + 确认对话框在场
/// 记「等用户裁决」，同样不释放。
#[test]
fn z03_running_and_waiting_states_never_release() {
    for status in [
        SessionStatus::Processing,
        SessionStatus::Thinking,
        SessionStatus::Compacting,
    ] {
        assert_eq!(
            natural_terminal_evidence(&status, Some(false), TurnTermination::Completed),
            NaturalTerminal::Undeterminable
        );
        assert!(
            !natural_terminal_evidence(&status, Some(false), TurnTermination::Completed)
                .allows_auto_relay()
        );
    }
    for dialog in [None, Some(false), Some(true)] {
        let evidence =
            natural_terminal_evidence(&SessionStatus::Waiting, dialog, TurnTermination::Completed);
        assert!(!evidence.allows_auto_relay());
        match dialog {
            Some(true) => assert_eq!(evidence, NaturalTerminal::WaitingForUser),
            _ => assert_eq!(evidence, NaturalTerminal::Undeterminable),
        }
    }
}

/// 稳定原因串只描述判据，不含任何会话内容；`Undeterminable` 与
/// `WaitingForUser` 必须能与 `NaturalComplete` 区分开（日志/回执可审计）。
#[test]
fn z03_reason_strings_are_stable_and_distinct() {
    assert_eq!(
        NaturalTerminal::NaturalComplete.reason(),
        "natural_complete"
    );
    assert_eq!(NaturalTerminal::WaitingForUser.reason(), "waiting_for_user");
    assert_eq!(NaturalTerminal::Undeterminable.reason(), "undeterminable");
}
