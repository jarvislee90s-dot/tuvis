//! 开发实测审批是顶层独立命名组。普通注册仍拒绝 PreToolUse。
use super::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_RENAME: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
}

const GROUP: &str = "tuvis-agy-approval";
const CONFLICT: &str = "approval_hooks_conflict";

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq)]
pub(crate) struct Owner {
    fragment: [u8; 32],
    revision: [u8; 32],
    identity: (u64, u64),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stage: Option<[u8; 16]>,
}

fn digest(value: &Value) -> [u8; 32] {
    Sha256::digest(value.to_string()).into()
}

// 输入已由 serde_json 验为合法 JSON。每个引号外的冒号对应一个对象字段，
// 若解析（包括转义后的同名键）吞掉任何字段，计数必然减少。
fn unique(snap: &HooksSnapshot) -> bool {
    fn count(v: &Value) -> usize {
        match v {
            Value::Array(a) => a.iter().map(count).sum(),
            Value::Object(m) => m.len() + m.values().map(count).sum::<usize>(),
            _ => 0,
        }
    }
    let mut quoted = false;
    let mut bytes = snap.raw.bytes();
    let mut fields = 0;
    while let Some(c) = bytes.next() {
        match c {
            b'\\' if quoted => {
                bytes.next();
            }
            b'"' => quoted = !quoted,
            b':' if !quoted => fields += 1,
            _ => (),
        }
    }
    count(&snap.value) == fields
}

fn observer(listener: &Path) -> Value {
    let item = json!({"type":"command","name":ANTIGRAVITY_HOOK_HANDLER_NAME,"command":helper_command_for(listener)});
    let mut events = json!({});
    for event in crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS {
        events[*event] = if is_antigravity_tool_event(event) {
            json!([{"matcher":ANTIGRAVITY_TOOL_MATCHER,"hooks":[item]}])
        } else {
            json!([item])
        };
    }
    events
}

fn snapshot(path: &Path) -> Result<HooksSnapshot, &'static str> {
    let snap = read_hooks_snapshot(path).map_err(|_| CONFLICT)?;
    if snap.identity.is_none() || !unique(&snap) {
        return Err(CONFLICT);
    }
    Ok(snap)
}

fn publish(path: &Path, before: &HooksSnapshot, content: &str) -> Result<(), &'static str> {
    if content.len() > 4 * 1024 * 1024 {
        return Err(CONFLICT);
    }
    commit_hooks_cas(path, &before.value, content, before.identity, &before.raw)
        .map_err(|_| CONFLICT)
}

fn try_lock(path: &Path) -> Result<HooksLock, &'static str> {
    let lock = open_hooks_lock(path).map_err(|_| CONFLICT)?;
    fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "approval_busy")?;
    Ok(HooksLock(lock))
}

/// 提交前由设置层持久化 owner。即使 rename 成功后进程立即退出，重启也只能清理这个对象。
pub(crate) struct Prepared {
    pub(crate) owner: Owner,
    stage: HooksStage,
    before: HooksSnapshot,
    _lock: HooksLock,
}

pub(crate) fn prepare(
    path: &Path,
    listener: &Path,
    command: &str,
) -> Result<Prepared, &'static str> {
    let lock = try_lock(path)?;
    let before = snapshot(path)?;
    if before.value != json!({"hooks":observer(listener)}) {
        return Err(CONFLICT);
    }
    let fragment = json!({"PreToolUse":[{"matcher":"^read_file$","hooks":[{"type":"command","command":command,"timeout":90}]}]});
    let mut text = before.raw.clone();
    let at = text.rfind('}').ok_or(CONFLICT)?;
    text.insert_str(at, &format!(",\n  \"{GROUP}\": {fragment}"));
    if text.len() > 4 * 1024 * 1024 {
        return Err(CONFLICT);
    }
    let tag = rand::random::<u128>();
    let stage = stage_hooks(path, &text, tag).map_err(|_| CONFLICT)?;
    let owner = Owner {
        fragment: digest(&fragment),
        revision: Sha256::digest(text.as_bytes()).into(),
        identity: hooks_file_identity(&stage.file).ok_or(CONFLICT)?,
        stage: Some(tag.to_be_bytes()),
    };
    Ok(Prepared {
        owner,
        stage,
        before,
        _lock: lock,
    })
}

impl Prepared {
    pub(crate) fn publish(self, path: &Path, listener: &Path) -> Result<(), &'static str> {
        verify(&self.stage.tmp, listener, &self.owner)?;
        self.stage
            .publish(
                path,
                &self.before.value,
                self.before.identity,
                &self.before.raw,
            )
            .map_err(|_| CONFLICT)?;
        #[cfg(test)]
        if let Some(probe) = AFTER_RENAME.take() {
            probe(path);
        }
        verify(path, listener, &self.owner)
    }
}

#[cfg(test)]
fn install(path: &Path, listener: &Path, command: &str) -> Result<Owner, &'static str> {
    let staged = prepare(path, listener, command)?;
    let owner = staged.owner.clone();
    staged.publish(path, listener)?;
    Ok(owner)
}

pub(crate) fn verify(path: &Path, listener: &Path, owner: &Owner) -> Result<(), &'static str> {
    let now = snapshot(path)?;
    if now.identity != Some(owner.identity)
        || <[u8; 32]>::from(Sha256::digest(now.raw.as_bytes())) != owner.revision
        || now.value["hooks"] != observer(listener)
        || digest(&now.value[GROUP]) != owner.fragment
    {
        return Err(CONFLICT);
    }
    Ok(())
}

pub(crate) fn remove(path: &Path, owner: &Owner) -> Result<(), &'static str> {
    let _lock = try_lock(path)?;
    if let Some(tag) = owner.stage {
        let tmp = path.with_extension(format!("json.cas-{:032x}.tmp", u128::from_be_bytes(tag)));
        if let Ok(file) = snapshot(&tmp) {
            if file.identity == Some(owner.identity)
                && <[u8; 32]>::from(Sha256::digest(file.raw.as_bytes())) == owner.revision
            {
                fs::remove_file(tmp).map_err(|_| CONFLICT)?;
            }
        }
    }
    if !path.try_exists().map_err(|_| CONFLICT)? {
        return Ok(());
    }
    let before = snapshot(path)?;
    let Some(member) = before.value.get(GROUP) else {
        return Ok(());
    };
    if before.identity != Some(owner.identity) || digest(member) != owner.fragment {
        return Err(CONFLICT);
    }
    // 无其他改动时逐字恢复，包括 BOM、空白、行尾。保留后来增加的其它组。
    let segment = format!(",\n  \"{GROUP}\": {member}");
    let text = if before.raw.contains(&segment) {
        before.raw.replacen(&segment, "", 1)
    } else {
        let mut doc = before.value.clone();
        doc.as_object_mut().ok_or(CONFLICT)?.shift_remove(GROUP);
        serde_json::to_string_pretty(&doc).map_err(|_| CONFLICT)?
    };
    let mut expected = before.value.clone();
    expected.as_object_mut().ok_or(CONFLICT)?.remove(GROUP);
    if serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).map_err(|_| CONFLICT)?
        != expected
    {
        return Err(CONFLICT);
    }
    publish(path, &before, &text)
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod tests;
