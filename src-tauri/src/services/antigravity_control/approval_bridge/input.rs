//! 只有明确可审阅的一次普通文本读取可进入等待。拒绝重复键、未知键和显式 null。
use serde::{Deserialize, Deserializer, Serialize};

use std::path::{Path, PathBuf};

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Hook {
    hook_event_name: String,
    conversation_id: String,
    root_conversation_id: String,
    workspace_paths: [String; 1],
    cwd: String,
    artifact_directory_path: String,
    transcript_path: String,
    model_name: String,
    #[serde(default, deserialize_with = "present")]
    last_user_input: Option<String>,
    step_idx: u32,
    tool_call: Tool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    id: String,
    name: String,
    args: ReadArgs,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub(crate) struct ReadArgs {
    pub path: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub start_line: Option<u32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub end_line: Option<u32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub byte_offset: Option<u64>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub root: String,
    pub workspace: PathBuf,
    pub data_dir: PathBuf,
    pub id: String,
    pub step: u32,
    pub args: ReadArgs,
}
impl Request {
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        let h: Hook = serde_json::from_slice(bytes).ok()?;
        if h.hook_event_name != "PreToolUse"
            || h.tool_call.name != "read_file"
            || h.root_conversation_id != h.conversation_id
            || h.workspace_paths[0] != h.cwd
            || h.model_name.trim().is_empty()
            || h.last_user_input.is_some_and(|s| s.contains('\0'))
        {
            return None;
        }
        let artifacts = Path::new(&h.artifact_directory_path);
        let data_dir = artifacts.parent()?.parent()?;
        if artifacts.as_os_str() != data_dir.join("brain").join(&h.conversation_id).as_os_str()
            || artifacts
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl")
                .as_os_str()
                != std::ffi::OsStr::new(&h.transcript_path)
        {
            return None;
        }
        let request = Self {
            root: h.conversation_id,
            workspace: h.cwd.into(),
            data_dir: data_dir.into(),
            id: h.tool_call.id,
            step: h.step_idx,
            args: h.tool_call.args,
        };
        request.validate()?;
        Some(request)
    }

    pub(super) fn validate(&self) -> Option<()> {
        if self.root.len() != 36
            || !self.root.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
            || self.id.is_empty()
            || self.id.len() > 128
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
            || !self.data_dir.ends_with(".gemini/antigravity-cli")
            || !self.data_dir.is_absolute()
            || !self.workspace.is_absolute()
            || [&self.data_dir, &self.workspace].iter().any(|p| {
                p.to_str().is_none_or(|s| {
                    s.chars().any(char::is_control)
                        || s.split(['/', '\\']).any(|part| matches!(part, "." | ".."))
                })
            })
        {
            return None;
        }
        let a = &self.args;
        let file = Path::new(&a.path);
        let name = file.file_name()?.to_str()?;
        if file.as_os_str() != self.workspace.join(name).as_os_str()
            || name.starts_with('.')
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
            || !matches!(file.extension()?.to_str()?, "txt" | "md")
            || a.start_line == Some(0)
            || a.end_line.is_some_and(|l| l < a.start_line.unwrap_or(1))
            || a.byte_offset.is_some_and(|n| {
                n > i64::MAX as u64 || a.start_line.is_some() || a.end_line.is_some()
            })
        {
            return None;
        }
        Some(())
    }
    pub(crate) fn revision(&self) -> String {
        // 结构体序列化顺序固定，缺省项不等同于显式值。
        super::digest(&serde_json::to_vec(&self.args).expect("serializable read arguments"))
    }
    pub(crate) fn matches_call(&self, step: u64, id: &str, name: &str, arguments: &[u8]) -> bool {
        step == u64::from(self.step)
            && id == self.id
            && name == "read_file"
            && arguments.len() <= super::MAX_BYTES
            && serde_json::from_slice::<ReadArgs>(arguments).is_ok_and(|args| args == self.args)
    }
}
