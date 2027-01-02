//! 共享合成会话与消息，父测试与真实 service fixture 使用同一份数据。
use serde_json::{json, Value};

pub(crate) const SID: &str = "ses_r3_scope";
pub(crate) const CREATED_SID: &str = "ses_tuvis_0123456789abcdef0123456789abcdef";

pub(crate) fn inbox_attachment_item() -> Value {
    json!({"id":"ibx-scope","sessionID":SID,"type":"user","time":{"created":111},
        "delivery":"queue","payload":{"text":"fixture","files":[{"data":"YWJj","mime":"text/plain",
            "source":{"type":"uri","uri":"file:///private.txt"},"name":"private.txt"}]}})
}

pub(crate) fn e2_item() -> Value {
    json!({"id":"msg_e2","sessionID":SID,"type":"user","time":{"created":111},
        "delivery":"queue","payload":{"text":"current"}})
}
