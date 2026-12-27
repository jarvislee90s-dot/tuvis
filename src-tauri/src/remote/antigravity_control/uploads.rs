//! 仅复用配对上传入口。客户端不能提供路径、类型、对象或目标目录。
use super::*;
use crate::remote::{
    attachments::{self, MAX_ATTACHMENT_BYTES},
    files,
};
use crate::services::antigravity_control::transport;
use axum::body::Body;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
const HEADER: &str = "x-antigravity-expected-binding";

fn parsed(raw: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse("http://localhost/").unwrap();
    url.set_query(Some(raw));
    url
}
fn fingerprint(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn folder_key(scope: &str) -> String {
    format!("agy-{}", fingerprint(scope.as_bytes()))
}

pub(in crate::remote) fn targeted(raw: &str, h: &HeaderMap) -> bool {
    h.contains_key(HEADER)
        || parsed(raw).query_pairs().any(|(k, v)| {
            let k = k.to_ascii_lowercase().replace(['_', '-'], "");
            let v = v.trim().to_ascii_lowercase();
            match k.as_str() {
                "agenttype" | "agent" | "tool" | "interactionroute" | "route" => v
                    .split(',')
                    .any(|s| s.trim().starts_with("antigravity") || s.trim().starts_with("agy")),
                "sessionid" | "sid" => v.starts_with("agy:"),
                _ => false,
            }
        })
}

pub(in crate::remote) async fn handle(
    st: Arc<RemoteState>,
    rt: Arc<Runtime>,
    roots: Option<Extension<files::ProtectedFileRoots>>,
    headers: HeaderMap,
    raw: &str,
    body: Body,
) -> Response {
    match upload(st, rt, roots, headers, raw, body).await {
        Ok(v) => api::json_no_store(StatusCode::OK, v),
        Err(DENIED) => api::antigravity::denied(),
        Err(s) => api::json_no_store(s, json!({"error":"attachment_rejected"})),
    }
}

async fn upload(
    st: Arc<RemoteState>,
    rt: Arc<Runtime>,
    roots: Option<Extension<files::ProtectedFileRoots>>,
    headers: HeaderMap,
    raw: &str,
    body: Body,
) -> Result<Value, StatusCode> {
    if !headers.contains_key(HEADER) || !dispatch::has_provider(&rt) {
        return Err(DENIED);
    }
    if raw.len() > 4096
        || headers.get_all(HEADER).iter().count() != 1
        || headers.contains_key("x-opencode-expected-binding")
    {
        return Err(BAD);
    }
    let token = headers[HEADER].to_str().map_err(|_| BAD)?.to_owned();
    if !id(&token) {
        return Err(BAD);
    }
    let mut params = HashMap::new();
    for (k, v) in parsed(raw).query_pairs() {
        if params.insert(k.into_owned(), v.into_owned()).is_some() {
            return Err(BAD);
        }
    }
    if params.remove("agent_type").as_deref() != Some("antigravity")
        || params.remove("interaction_route").as_deref() != Some("antigravity_cli")
    {
        return Err(DENIED);
    }
    let host = params.remove("expected_host_id").ok_or(BAD)?;
    let sid = params.remove("session_id").ok_or(BAD)?;
    let name = params.remove("name").ok_or(BAD)?;
    if !params.is_empty()
        || name.trim().is_empty()
        || name.contains(['/', '\\', '\0', '\u{fffd}'])
        || name == "."
        || name == ".."
    {
        return Err(BAD);
    }
    if parse_session_id(&sid).ok_or(BAD)?.0 != ProcessForm::Cli {
        return Err(DENIED);
    }
    let cookie = device(&headers)?;
    let check = {
        let (st, rt, cookie, host, sid, token) = (
            st.clone(),
            rt.clone(),
            cookie.clone(),
            host.clone(),
            sid.clone(),
            token.clone(),
        );
        move || {
            let t = dispatch::upload_target(&st, &rt, &cookie, &host, &sid, &token)?;
            let cwd = &t.peer.cwd;
            let protected = roots.as_ref().ok_or(DENIED)?.0().map_err(|_| BUSY)?;
            let base = cwd.join(attachments::ATTACHMENT_DIR_NAME);
            let folder = folder_key(&transport::binding(&t, "", &[], false).0);
            if [
                base.join(attachments::STAGING_DIR_NAME),
                base.join(folder),
                cwd.join(".git/info/exclude"),
            ]
            .iter()
            .any(|p| files::protected_attachment_metadata_path(p, &protected))
            {
                return Err(DENIED);
            }
            if attachments::project_key(cwd).ok() != Some(t.workspace) {
                return Err(STALE);
            }
            Ok(t)
        }
    };
    let check_first = check.clone();
    let t = tokio::task::spawn_blocking(check_first)
        .await
        .map_err(|_| BUSY)??;
    rt.throttle_upload(&t.device)?;
    let mut sizes = headers.get_all("content-length").iter();
    let declared = if let Some(n) = sizes.next() {
        if sizes.next().is_some() {
            return Err(BAD);
        }
        let len = n
            .to_str()
            .map_err(|_| BAD)?
            .parse::<u64>()
            .map_err(|_| BAD)?;
        if len > MAX_ATTACHMENT_BYTES as u64 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        Some(len as usize)
    } else {
        None
    };
    use futures::StreamExt;
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    // 每块之间仅复查设备、监听和票据，不对每个网络分片强扫宿主。
    // 长时间没有分片也会独立观察撤权，不能用低速持续送块延长票据。
    let expiry = tokio::time::Instant::from_std(rt.upload_deadline(&token)?);
    let validate = {
        let (st, rt, cookie, host, sid, token) = (
            st.clone(),
            rt.clone(),
            cookie.clone(),
            host.clone(),
            sid.clone(),
            token.clone(),
        );
        let expected = t.clone();
        move || -> Result<(), StatusCode> {
            if !dispatch::attachment_allowed(&rt)
                || rt.ticket_for(&sid, &token, true)? != expected
                || auth(&st, &rt, &cookie, &host, &sid)?
                    != (expected.device.clone(), expected.pairing)
            {
                return Err(DENIED);
            }
            Ok(())
        }
    };
    let mut idle = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let chunk = tokio::select! {
            biased;
            _ = tokio::time::sleep_until(expiry) => return Err(STALE),
            _ = tokio::time::sleep_until(idle) => return Err(StatusCode::REQUEST_TIMEOUT),
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                tokio::task::spawn_blocking(validate.clone()).await.map_err(|_|BUSY)??;
                continue;
            }
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk.map_err(|_| BAD)?;
        if chunk.len() > MAX_ATTACHMENT_BYTES - bytes.len() {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        if declared.is_some_and(|n| bytes.len() + chunk.len() > n) {
            return Err(BAD);
        }
        tokio::task::spawn_blocking(validate.clone())
            .await
            .map_err(|_| BUSY)??;
        if !chunk.is_empty() {
            idle = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        }
        bytes.extend_from_slice(&chunk);
    }
    if declared.is_some_and(|n| n != bytes.len()) {
        return Err(BAD);
    }
    let (cancelled, _guard) = tokio::sync::oneshot::channel::<()>();
    let publish = move || -> Result<Value, StatusCode> {
        let scope = transport::binding(&t, "", &[], false).0;
        let folder = folder_key(&scope);
        let cwd = &t.peer.cwd;
        let fingerprint = fingerprint(&bytes);
        if check()? != t || cancelled.is_closed() {
            return Err(STALE);
        }
        #[cfg(test)]
        rt.upload_writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut copy =
            attachments::BoundCopy::write(cwd, &t.workspace, &folder, &name, &bytes, || {
                check().as_ref() == Ok(&t) && !cancelled.is_closed()
            })
            .map_err(|_| STALE)?;
        #[cfg(test)]
        if let Some(hook) = rt
            .fixture
            .as_ref()
            .and_then(|f| f.before_issue.lock().unwrap().take())
        {
            hook(&copy.path)
        }
        if check()? != t {
            return Err(STALE);
        }
        let path = copy.path.to_str().ok_or(BAD)?;
        if path.contains(['&', '"', '\n', '\r', '<', '>']) {
            return Err(BAD);
        }
        let object = format!("{:032x}", rand::random::<u128>());
        let (file, dirs) = copy.verify(&bytes).map_err(|_| STALE)?;
        let image = bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            || bytes.starts_with(b"\xff\xd8\xff")
            || bytes.starts_with(b"GIF89a")
            || bytes.starts_with(b"GIF87a")
            || bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP");
        if cancelled.is_closed() {
            return Err(STALE);
        }
        dispatch::issue_upload(
            &st,
            &rt,
            &cookie,
            &sid,
            &token,
            &t,
            &ledger::Upload {
                id: &object,
                device: &t.device,
                host: &host,
                scope: &scope,
                stamp: &outbox::stamp(&t),
                folder: &folder,
                path,
                file: &file,
                dirs: &dirs,
                size: bytes.len(),
                fingerprint: &fingerprint,
                image,
            },
            &cancelled,
        )?;
        copy.commit();
        let mut result = json!({"objectId":object,"viewId":outbox::view_id(&t),"path":copy.path,"size":bytes.len(),"isImage":image});
        if check().as_ref() != Ok(&t) || !copy.still_named() {
            return Err(STALE);
        }
        if let Some(warning) = copy.exclude_warning(cwd) {
            result["excludeWarning"] = json!(warning)
        }
        if check().as_ref() != Ok(&t) || !copy.still_named() {
            return Err(STALE);
        }
        if let Some(home) = (st.home_source)() {
            attachments::append_index_entry(
                std::path::Path::new(&home),
                &attachments::AttachmentIndexEntry {
                    project: cwd.to_string_lossy().into_owned(),
                    session: sid,
                    tool: "antigravity".into(),
                    name: attachments::sanitize_file_name(&name),
                    path: copy.path.to_string_lossy().into_owned(),
                    size: bytes.len() as u64,
                    ts: (st.now_source)(),
                },
            );
        }
        Ok(result)
    };
    tokio::task::spawn_blocking(publish)
        .await
        .map_err(|_| BUSY)?
}

#[test]
fn agy_p4_t19_folder() {
    let a = folder_key("host/cli:1:a");
    assert_ne!(a, folder_key("host/cli:2:a"));
    assert_ne!(a, folder_key("host/cli:1:b"));
    assert!(!a.contains([':', '/', '\\']));
    assert_eq!(a.len(), 68);
}
#[test]
fn agy_p4_t20_paths() {
    assert_eq!(
        render_attachments(&[(true, "a.png".into()), (false, "b.md".into())]),
        "<image path=\"a.png\">\n<file path=\"b.md\">"
    );
}

use crate::services::antigravity_control::evidence::Target;
use rusqlite::{params, Connection};

fn render_attachments(files: &[(bool, String)]) -> String {
    files
        .iter()
        .map(|(image, path)| {
            let tag = if *image { "image" } else { "file" };
            format!(r#"<{tag} path="{path}">"#)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn markup(text: &str) -> bool {
    text.split('<').skip(1).any(|s| {
        let s = s.trim_start().to_ascii_lowercase();
        ["image", "file"].iter().any(|tag| {
            s.strip_prefix(tag).is_some_and(|tail| {
                tail.starts_with(char::is_whitespace)
                    && tail.split('>').next().is_some_and(|attrs| {
                        attrs
                            .split('=')
                            .take(attrs.matches('=').count())
                            .any(|left| {
                                let key = left.trim_end();
                                key.ends_with("path") || key.ends_with("src")
                            })
                    })
            })
        })
    })
}

#[derive(Clone, PartialEq)]
pub(super) struct FileRef {
    pub id: String,
    pub path: String,
    pub size: usize,
    pub image: bool,
    folder: String,
    file: String,
    dirs: String,
    hash: String,
    expires: i64,
}
impl FileRef {
    pub fn remaining_ms(&self) -> i64 {
        self.expires
            .saturating_sub(chrono::Utc::now().timestamp_millis())
            .clamp(0, 600000)
    }
    pub fn read(&self, t: &Target) -> Option<String> {
        if self.expires <= chrono::Utc::now().timestamp_millis()
            || self.folder != folder_key(&transport::binding(t, "", &[], false).0)
            || self.path.contains(['"', '<', '>', '&', '\n', '\r'])
        {
            return None;
        }
        attachments::BoundCopy::read_digest(
            &t.peer.cwd,
            &t.workspace,
            &self.folder,
            std::path::Path::new(&self.path),
            &self.file,
            &self.dirs,
            self.size,
        )
        .ok()
        .filter(|h| *h == self.hash)
    }
}
pub(super) fn refs(
    c: &Connection,
    t: &Target,
    ids: &[String],
    owner: Option<&str>,
) -> rusqlite::Result<Vec<FileRef>> {
    let scope = transport::binding(t, "", &[], false).0;
    let stamp = outbox::stamp(t);
    ids.iter().map(|id|c.query_row("SELECT path,size,is_image,folder_key,file_key,dir_key,fingerprint,expires_ms FROM agy_uploads WHERE object_id=?1 AND device=?2 AND host=?3 AND scope=?4 AND view_stamp=?5 AND owner_action IS ?6",
 params![id,t.device,t.host,scope,stamp,owner],|r|Ok(FileRef{id:id.clone(),path:r.get(0)?,size:r.get::<_,u32>(1)? as usize,image:r.get(2)?,folder:r.get(3)?,file:r.get(4)?,dirs:r.get(5)?,hash:r.get(6)?,expires:r.get(7)?}))).collect()
}
#[derive(Clone)]
pub(super) struct Delivery {
    pub files: Vec<FileRef>,
    pub body: String,
}
impl Delivery {
    pub fn prepare(
        #[cfg_attr(not(test), allow(unused_variables))] rt: &Runtime,
        st: &RemoteState,
        t: &Target,
        text: &str,
        ids: &[String],
        owner: Option<&str>,
    ) -> Result<Self, (StatusCode, Option<usize>)> {
        if ids.len() > 32 || markup(text) {
            return Err((BAD, None));
        }
        let files = if ids.is_empty() {
            vec![]
        } else {
            st.store.with(|c| {
                ids.iter()
                    .enumerate()
                    .map(|(i, id)| {
                        if ids[..i].contains(id) {
                            return Err((BAD, Some(i)));
                        }
                        refs(c, t, std::slice::from_ref(id), owner)
                            .map_err(|e| match e {
                                rusqlite::Error::QueryReturnedNoRows => (STALE, Some(i)),
                                _ => (BUSY, None),
                            })?
                            .pop()
                            .ok_or((STALE, Some(i)))
                    })
                    .collect::<Result<Vec<_>, _>>()
            })?
        };
        let mut body = text.to_owned();
        if !files.is_empty() {
            if !body.is_empty() {
                body.push('\n')
            }
            body.push_str(&render_attachments(
                &files
                    .iter()
                    .map(|f| (f.image, f.path.clone()))
                    .collect::<Vec<_>>(),
            ));
        }
        if body.len() > 32768 {
            return Err((BAD, None));
        }
        let result = Self { files, body };
        for (i, f) in result.files.iter().enumerate() {
            #[cfg(test)]
            if let Some(fix) = &rt.fixture {
                fix.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            f.read(t).ok_or((STALE, Some(i)))?;
        }
        Ok(result)
    }
    pub fn read(&self, t: &Target) -> Result<Vec<String>, usize> {
        self.files
            .iter()
            .enumerate()
            .map(|(i, f)| f.read(t).ok_or(i))
            .collect()
    }
    pub fn matches(&self, c: &Connection, t: &Target, owner: Option<&str>) -> bool {
        self.files.is_empty()
            || self
                .files
                .iter()
                .all(|f| f.expires > chrono::Utc::now().timestamp_millis())
                && refs(
                    c,
                    t,
                    &self.files.iter().map(|f| f.id.clone()).collect::<Vec<_>>(),
                    owner,
                )
                .is_ok_and(|r| r == self.files)
    }
}

#[test]
fn agy_p4_t20_inline_src() {
    assert!(markup("<image src=\"/test/a\">"));
    assert!(!markup("which file path or image?"));
}
