use super::read_antigravity_hook_events_from;
use crate::monitor::antigravity::statusline::{read_all_statusline_frames, read_statusline_frame};
use std::{fs, path::Path};

const HOOK: &str = r#"{"event":"PreInvocation","ts":12,"last_event_at":"12","session_id":"probe","conversationId":"probe"}"#;
const FRAME: &str = r#"{"conversationId":"probe","status":"idle","ts":12}"#;
const EVENTS: [(&str, &str); 2] = [
    ("ag-cli-probe.json", HOOK),
    ("ag-statusline-probe.json", FRAME),
];

fn seen(dir: &Path) -> (usize, usize, bool) {
    (
        read_antigravity_hook_events_from(dir, 13).len(),
        read_all_statusline_frames(dir).len(),
        read_statusline_frame(dir, "probe").is_some(),
    )
}

#[test]
fn agy_r6_t06_03_fix2_legacy_directories() {
    for parent in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let events = home.join(".tuvis/events");
        fs::create_dir_all(&events).unwrap();
        for (name, body) in EVENTS {
            fs::write(events.join(name), body).unwrap();
        }
        assert_eq!(seen(&events), (1, 1, true));
        let moved = tmp.path().join("outside");
        let link = if parent {
            events.parent().unwrap()
        } else {
            &events
        };
        fs::rename(link, &moved).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&moved, link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(&moved)
            .output()
            .unwrap()
            .status
            .success());
        assert_eq!(seen(&events), (0, 0, false));
    }
}

#[test]
fn agy_r6_t06_03_fix2_legacy_leaves() {
    for mode in [
        "hardlink",
        "oversize",
        #[cfg(unix)]
        "symlink",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let events = tmp.path().join(".tuvis/events");
        fs::create_dir_all(&events).unwrap();
        for (name, body) in EVENTS {
            let sentinel = tmp.path().join(name);
            let leaf = events.join(name);
            fs::write(&sentinel, body).unwrap();
            match mode {
                "hardlink" => fs::hard_link(&sentinel, leaf).unwrap(),
                "oversize" => fs::write(leaf, format!("{body}{}", " ".repeat(256 * 1024))).unwrap(),
                #[cfg(unix)]
                "symlink" => std::os::unix::fs::symlink(&sentinel, leaf).unwrap(),
                _ => unreachable!(),
            }
        }
        assert_eq!(seen(&events), (0, 0, false), "{mode}");
        for (name, body) in EVENTS {
            assert_eq!(fs::read_to_string(tmp.path().join(name)).unwrap(), body);
        }
    }
}
