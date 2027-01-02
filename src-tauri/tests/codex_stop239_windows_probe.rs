//! Owner-run on an unlocked Windows 11 session with the official Codex app open, using
//! synthetic research threads ONLY. No control action, no focus change, no Invoke entry.
//! Optional exact, locally observed comparison hints (never production configuration):
//! TUVIS_STOP239_LABEL, TUVIS_STOP239_CONTROL_ID, TUVIS_STOP239_THREAD_ANCHOR,
//! TUVIS_STOP239_TURN_ANCHOR. Omit unknown hints; no label/anchor is guessed.
//! For A→B or T1→T2 sampling set TUVIS_STOP239_SAMPLES=3 and switch manually between
//! snapshots. Capture build/locale, equalities/counts, missing witnesses/restrictions.
//! Counts on incomplete rows are not evidence of absence. A match never enables Stop.
#![cfg(windows)]
use multi_agents_manager_lib::services::codex_desktop_stop::windows_uia::{
    ProbeHints, ReadOnlyProbe,
};
#[test]
#[ignore = "requires an owner-operated unlocked Windows desktop; read-only evidence"]
fn codex_stop239_windows_read_only() {
    let get = |s| std::env::var(s).unwrap_or_default();
    let hints = ProbeHints {
        stop_label: get("TUVIS_STOP239_LABEL"),
        control_id: get("TUVIS_STOP239_CONTROL_ID"),
        thread_anchor: get("TUVIS_STOP239_THREAD_ANCHOR"),
        turn_anchor: get("TUVIS_STOP239_TURN_ANCHOR"),
    };
    let samples = get("TUVIS_STOP239_SAMPLES")
        .parse::<usize>()
        .unwrap_or(1)
        .clamp(1, 8);
    let mut probe = ReadOnlyProbe::default();
    let mut complete = 0;
    for i in 0..samples {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        match probe.sample(hints.clone()) {
            Ok(rows) if rows.is_empty() => println!(
                "sample={} no verified visible official window; NOT a native PASS",
                i + 1
            ),
            Ok(rows) => {
                for row in rows {
                    complete += usize::from(row.complete);
                    println!("sample={} {row:?}", i + 1);
                }
            }
            Err(reason) => println!("sample={} unavailable: {reason}; NOT a native PASS", i + 1),
        }
    }
    assert!(
        complete > 0,
        "No complete authorized read-only sample; native acceptance NOT demonstrated"
    );
    println!("Read-only sampling ended. Invocations=0; production Stop profile unverified.");
}
