//! 仅在 macOS 已核实的托管服务交付时使用。不得从进程 cwd 推断原生项目。
use super::{unverified, NativeClient, NativeError};
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};

// 只随本次逐窗读取在内存中传递，不进入公开 DTO 或持久记录。
// 绑定之前只保存读数；绑定之后任何一次明确冲突都会撤销原首句。
#[derive(Default)]
pub(crate) struct CreationObservation {
    correlation: Option<String>,
    owner: OnceLock<Arc<Location>>,
    changed: AtomicBool,
}

impl CreationObservation {
    fn correlation(root: &Value) -> Option<&str> {
        root.pointer("/metadata/tuvisCreateRequest")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty() && key.len() <= 128)
    }
    pub(crate) fn capture(root: &Value) -> Self {
        Self {
            correlation: Self::correlation(root).map(str::to_owned),
            ..Default::default()
        }
    }
    pub(crate) fn bind(&self, owner: &Arc<Location>) -> bool {
        let frozen = self.owner.get_or_init(|| owner.clone());
        if !Arc::ptr_eq(frozen, owner) {
            return false;
        }
        (owner.current()
            && !self.changed.load(Ordering::Acquire)
            && self.correlation.is_some()
            && self.correlation == owner.correlation)
            || owner.reject()
    }
    pub(crate) fn check(&self, root: &Value) -> bool {
        if Self::correlation(root) != self.correlation.as_deref() {
            self.changed.store(true, Ordering::Release);
        }
        self.owner
            .get()
            .is_none_or(|owner| self.bind(owner) && owner.matches_data(root))
    }
}

pub(crate) struct Location {
    sid: String,
    directory: String,
    project: String,
    correlation: Option<String>,
    creation: u64,
    contradicted: AtomicBool,
    membership: OnceLock<u128>,
}

impl Location {
    pub(crate) fn for_creation(
        client: &NativeClient,
        data: &Value,
        sid: &str,
        record: &crate::database::dao::opencode_creates::CreateRecord,
        original: Option<Arc<Self>>,
    ) -> Result<Option<Arc<Self>>, NativeError> {
        let Some(peer) = client.verified_peer() else {
            return if original.is_none() {
                Ok(None)
            } else {
                Err(unverified())
            };
        };
        if let Some(pin) = original {
            if !pin.matches(data)
                || !pin.same_target(sid, &record.project.path, peer.creation)
                || record.correlation_key != pin.correlation
                || record.expected_session_id().as_deref() != Some(sid)
            {
                pin.reject();
                return Err(unverified());
            }
            return Ok(Some(pin));
        }
        if record.window_attempted || record.expected_session_id().as_deref() != Some(sid) {
            return Err(unverified());
        }
        Self::capture(
            client,
            data,
            sid,
            &record.project.path,
            record.correlation_key.as_deref(),
        )
    }

    pub(crate) fn capture(
        client: &NativeClient,
        data: &Value,
        sid: &str,
        directory: &str,
        correlation: Option<&str>,
    ) -> Result<Option<Arc<Self>>, NativeError> {
        let Some(peer) = client.verified_peer() else {
            return Ok(None);
        };
        Self::from_record(data, sid, directory, correlation, peer.creation)
            .map(Arc::new)
            .map(Some)
            .ok_or_else(unverified)
    }

    pub(super) fn from_record(
        value: &Value,
        sid: &str,
        directory: &str,
        correlation: Option<&str>,
        creation: u64,
    ) -> Option<Self> {
        let data = value.get("data")?;
        let project = data.get("projectID")?.as_str()?;
        if project.is_empty()
            || project.trim() != project
            || project.chars().any(char::is_control)
            || !std::path::Path::new(directory).is_absolute()
            || sid.is_empty()
            || creation == 0
        {
            return None;
        }
        let pin = Self {
            sid: sid.into(),
            directory: directory.into(),
            project: project.into(),
            correlation: correlation.map(str::to_owned),
            creation,
            contradicted: AtomicBool::new(false),
            membership: OnceLock::new(),
        };
        pin.matches(value).then_some(pin)
    }

    // 首次直接原窗被识别时冻结成员修订，失联、换窗再切回不能复活旧请求。
    pub(super) fn same_membership(&self, revision: u128) -> bool {
        (self.current() && *self.membership.get_or_init(|| revision) == revision) || self.reject()
    }

    pub(super) async fn verify_until(
        &self,
        deadline: std::time::Instant,
        authorized: &(dyn Fn() -> bool + Send + Sync),
        read: impl std::future::Future<Output = Result<Value, NativeError>>,
    ) -> bool {
        if !self.current() || !authorized() || std::time::Instant::now() >= deadline {
            return false;
        }
        let Ok(Ok(value)) = tokio::time::timeout_at(deadline.into(), read).await else {
            return false;
        };
        std::time::Instant::now() < deadline && authorized() && self.matches(&value)
    }

    pub(super) fn current(&self) -> bool {
        !self.contradicted.load(Ordering::Acquire)
    }
    pub(crate) fn reject(&self) -> bool {
        self.contradicted.store(true, Ordering::Release);
        false
    }
    pub(super) fn same_target(&self, sid: &str, dir: &str, creation: u64) -> bool {
        self.current() && self.sid == sid && self.directory == dir && self.creation == creation
    }
    pub(crate) fn matches_scope(&self, sid: &str, dir: &str, project: &str, creation: u64) -> bool {
        (self.same_target(sid, dir, creation) && self.project == project) || self.reject()
    }
    pub(crate) fn matches(&self, value: &Value) -> bool {
        self.matches_data(&value["data"])
    }

    pub(in crate::services::opencode_native) fn matches_data(&self, data: &Value) -> bool {
        (self.current()
            && data["id"] == self.sid
            && data["projectID"] == self.project
            && data["location"]["directory"] == self.directory
            && self
                .correlation
                .as_ref()
                .is_none_or(|key| data["metadata"]["tuvisCreateRequest"] == *key))
            || self.reject()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn r3_location_freezes_exact_session_project_directory_and_creation_request() {
        let data = json!({"data":{"id":"ses_origin","projectID":"prj","location":{"directory":"/lab/p"},"metadata":{"tuvisCreateRequest":"original"}}});
        let capture =
            |v: &Value| Location::from_record(v, "ses_origin", "/lab/p", Some("original"), 7);
        for (field, value) in [
            ("/data/id", json!("ses_other")),
            ("/data/projectID", json!("other")),
            ("/data/projectID", json!("")),
            ("/data/projectID", Value::Null),
            ("/data/location/directory", json!("/lab/./p")),
            ("/data/location/directory", json!("/lab/p/")),
            ("/data/location/directory", json!("relative")),
            ("/data/location/directory", Value::Null),
            ("/data/metadata/tuvisCreateRequest", json!("other")),
        ] {
            let mut changed = data.clone();
            *changed.pointer_mut(field).unwrap() = value;
            let pin = capture(&data).unwrap();
            assert!(pin.matches(&data));
            assert!(!pin.matches(&changed));
            assert!(!pin.matches(&data), "contradiction must remain terminal");
        }
        for bad in [json!(" "), json!(1), json!(""), Value::Null] {
            let mut changed = data.clone();
            changed["data"]["projectID"] = bad;
            assert!(capture(&changed).is_none());
        }
        let pin = capture(&data).unwrap();
        assert!(pin.matches_scope("ses_origin", "/lab/p", "prj", 7));
        assert!(!pin.matches_scope("ses_origin", "/lab/p", "prj", 8));
        assert!(!pin.matches_scope("ses_origin", "/lab/p", "prj", 7));
        assert!(!capture(&data)
            .unwrap()
            .matches_scope("ses_origin", "/lab/p", "other", 7));
    }

    #[tokio::test]
    async fn r3_location_deadline_and_revocation_never_accept_late_evidence() {
        use std::time::{Duration, Instant};
        let data =
            json!({"data":{"id":"ses_origin","projectID":"p","location":{"directory":"/project"}}});
        let pin = Location::from_record(&data, "ses_origin", "/project", None, 1).unwrap();
        let permit = AtomicBool::new(true);
        let auth = || permit.load(Ordering::Acquire);
        let deadline = Instant::now() + Duration::from_millis(20);
        let peer = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(data.clone())
        };
        assert!(!pin.verify_until(deadline, &auth, peer).await);
        assert!(
            !pin.verify_until(deadline, &auth, async { panic!("expired read started") })
                .await
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        assert!(
            pin.verify_until(deadline, &auth, async { Ok(data.clone()) })
                .await
        );
        assert!(
            !pin.verify_until(deadline, &auth, async {
                permit.store(false, Ordering::Release);
                Ok(data.clone())
            })
            .await
        );
        assert!(
            !pin.verify_until(deadline, &auth, async { panic!("revoked read started") })
                .await
        );
        assert!(pin.same_membership(15));
        assert!(!pin.same_membership(16));
        assert!(!pin.same_membership(15));
    }
}
