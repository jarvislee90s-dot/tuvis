//! 每处切点使用新影子根。计数依据真实客户端子进程写入的启动标记与重开后的持久账本。
use super::*;

fn expected_rejection(case: &str, reason: &str) -> bool {
    matches!(
        (case, reason),
        ("t11_revoke", "dev_grant_missing") | ("t11_generation_handoff", "ticket_stale")
    )
}

#[test]
fn agy_r6_t14_02_reject_wrong_cut() {
    for case in ["t11_revoke", "t11_generation_handoff"] {
        for wrong in [
            "spawn_failed",
            "worker_failed",
            "permit_busy",
            "ledger_unavailable",
            "",
        ] {
            assert!(!expected_rejection(case, wrong));
        }
    }
    assert!(!expected_rejection("t11_revoke", "ticket_stale"));
    assert!(!expected_rejection(
        "t11_generation_handoff",
        "dev_grant_missing"
    ));
}

fn check(case: &str, mode: &str, markers: &[&str], expected: usize) {
    let stages = run_mode(case, 1, mode, |home| {
        let starts = home.join("delivery.started");
        let actual = if starts.try_exists().unwrap() {
            fs::read_to_string(starts).unwrap().lines().count()
        } else {
            0
        };
        assert_eq!(actual, expected, "{case}/{mode}: 实际创建次数");
        let c = resource_db(home);
        let count = |sql| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT count(*) FROM agy_actions"), 1);
        assert_eq!(
            count("SELECT count(*) FROM agy_http_actions WHERE action='a11'"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM agy_actions WHERE action='a11' AND kind='send'"),
            1
        );
        if matches!(case, "t11_generation_handoff" | "t11_revoke") {
            let reason: String = c
                .query_row(
                    "SELECT reason FROM agy_actions WHERE action='a11' AND phase='notSent'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(
                expected_rejection(case, &reason),
                "{case}: unexpected rejection {reason}"
            );
            eprintln!("cut.{case}.persisted.{reason}");
        }
        if mode == "cut-i4" {
            assert_eq!(count("SELECT count(*) FROM agy_client_lease WHERE consumed=1 AND pid IS NULL AND born IS NULL AND phase='launching'"),1);
            assert_eq!(count("SELECT count(*) FROM agy_client_history"), 0);
            assert_eq!(count("SELECT count(*) FROM agy_actions WHERE phase='unknown' AND reason='manualNotObserved'"),1);
        } else {
            assert_eq!(count("SELECT count(*) FROM agy_client_lease"), 0);
            if actual == 1 {
                assert_eq!(count("SELECT count(*) FROM agy_client_history WHERE action='a11' AND pid IS NOT NULL AND born IS NOT NULL"),1);
            }
            if mode == "decline" {
                assert_eq!(count("SELECT count(*) FROM agy_client_history WHERE action='a11' AND verdict='notCreated'"),1);
            }
        }
        eprintln!("cut.{case}.{mode}.starts.{actual}");
    });
    let mut iter = stages.iter();
    for marker in markers {
        assert!(iter.any(|s| s == marker), "{case}/{mode} missing {marker}");
    }
}

pub(super) fn run() {
    check(
        "t11_generation",
        "",
        &["generation.fresh.ready", "generation.old.ticket.rejected"],
        0,
    );
    check(
        "t11_generation_handoff",
        "",
        &[
            "handoff.worker.paused",
            "handoff.worker.released",
            "cut.C2.04.blocked.no-supervisor",
            "generation.handoff.notSent",
        ],
        0,
    );
    check(
        "t11_revoke",
        "",
        &[
            "first.checking",
            "cut.C2.04.blocked.no-supervisor",
            "no.effect",
        ],
        0,
    );
    check(
        "t11_lost",
        "cut-late",
        &[
            "response.lost",
            "cut.waiting.original",
            "lost.get.only",
            "delivery.once",
        ],
        1,
    );
    check(
        "t11_real",
        "cut-stale",
        &[
            "first.checking",
            "cut.waiting.original",
            "cut.stale.rejected",
        ],
        1,
    );
    check(
        "t11_lost",
        "cut-change",
        &[
            "response.lost",
            "cut.waiting.original",
            "cut.other-root.unsettled",
        ],
        1,
    );
    check(
        "t11_real",
        "running",
        &["restart.both.blocked", "restart.both.ready"],
        1,
    );
    check(
        "t11_real",
        "cut-i4",
        &[
            "restart.both.blocked",
            "cut.i4.owner-lost",
            "cut.i4.foreign-rejected",
            "cut.i4.blocked",
        ],
        0,
    );
    check(
        "t11_real",
        "decline",
        &["restart.both.blocked", "restart.both.ready"],
        0,
    );
}
