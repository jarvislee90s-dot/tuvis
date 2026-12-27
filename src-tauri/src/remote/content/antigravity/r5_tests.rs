//! R5 Task 07：记录身份核验与实际读取使用同一文件对象。
use super::*;
use std::fs;

#[cfg(test)]
mod samples {
    pub(super) const INPUT: &str = "测试";
    pub(super) const RESPONSE: &str = "你好，连接正常。";
}

fn write_cli(home: &Path, id: &str, body: &str) {
    let path = home
        .join(".gemini/antigravity-cli/brain")
        .join(id)
        .join(crate::monitor::antigravity::transcript::LOG);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

#[test]
fn agy_r5_t07_read_form_from_verified_handle_uses_same_file_object() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let body = format!(
        "{}\n{}\n",
        serde_json::json!({"step_index":0,"conversation_id":"root-r5","type":"USER_INPUT","status":"DONE","content":samples::INPUT}),
        serde_json::json!({"step_index":1,"conversation_id":"root-r5","type":"PLANNER_RESPONSE","status":"DONE","content":samples::RESPONSE})
    );
    write_cli(home, "root-r5", &body);
    let (mut handle, path) = open_form_handle(home, "root-r5", ProcessForm::Cli).unwrap();
    // 打开句柄后替换路径文件：同一句柄读取仍应来自原对象，不跟随路径换成新内容。
    let replacement = home.join("replacement.jsonl");
    fs::write(
        &replacement,
        format!(
            "{}\n",
            serde_json::json!({"step_index":1,"conversation_id":"root-r5","type":"PLANNER_RESPONSE","status":"DONE","content":"EVIL"})
        ),
    )
    .unwrap();
    fs::rename(&replacement, &path).unwrap();
    let recorded =
        read_form_from_handle(home, &mut handle, "root-r5", None, 200, 0, ProcessForm::Cli)
            .expect("same verified handle must still read original object");
    let text: Vec<_> = recorded
        .page
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect();
    assert!(text.contains(&"测试"));
    assert!(text.contains(&"你好，连接正常。"));
    assert!(!text.contains(&"EVIL"));
}
