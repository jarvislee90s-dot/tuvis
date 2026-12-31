//! macOS 受控创建和历史恢复的起窗计划。仅本次已核实的登记、程序与环境可交付。
//! 计划不授予首句或原窗的写权限；显式路径与普通路径之间没有错误回退。
#[cfg(target_os = "macos")]
pub(crate) mod delivery;
#[cfg(target_os = "macos")]
pub(crate) mod location;
use super::{
    client::NativeClient,
    types::{codes, NativeError, ServiceDescriptor},
    NativeHub,
};
use crate::inject::resume;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

// 仅该架构/形态已有原 SID、原目录和托管连接的隔离实证。版本只选择候选，
// 仍须通过下方的现场进程、环境、登记、观察插件及逐操作契约核验。
#[cfg(all(target_os = "macos", any(target_arch = "aarch64", test)))]
const MANAGED_SESSION_BUILD: &str = "2.6.6";

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Launch {
    entry: PathBuf,
    pub program: PathBuf,
    pub digest: String,
    pub managed_env: Option<Vec<(String, String)>>,
    creation: Option<u64>,
    registration: String,
}

fn unverified() -> NativeError {
    NativeError::new(
        codes::OC_RUNTIME_UNVERIFIED,
        "OpenCode launch program, service or environment could not be verified",
    )
}

impl Launch {
    pub(crate) fn program_pin(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        for part in [
            self.entry.as_os_str().as_encoded_bytes(),
            self.program.as_os_str().as_encoded_bytes(),
            self.digest.as_bytes(),
        ] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part);
        }
        hash.update(serde_json::to_vec(&self.managed_env).expect("string pairs"));
        if self.managed_env.is_none() {
            for key in ["HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"] {
                let value = std::env::var_os(key).unwrap_or_default();
                hash.update((value.len() as u64).to_le_bytes());
                hash.update(value.as_encoded_bytes());
            }
        }
        hash.finalize().into()
    }

    pub(crate) fn pin(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(self.program_pin());
        hash.update(self.creation.unwrap_or_default().to_le_bytes());
        hash.update(self.registration.as_bytes());
        hash.finalize().into()
    }

    pub(crate) fn verify_peer(&self, client: &NativeClient) -> Result<(), NativeError> {
        #[cfg(target_os = "macos")]
        if client.verified_peer().map(|peer| peer.creation) != self.creation {
            return Err(unverified());
        }
        #[cfg(not(target_os = "macos"))]
        let _ = client;
        Ok(())
    }

    pub(crate) fn verify_pin(&self, expected: Option<[u8; 32]>) -> Result<(), NativeError> {
        if expected != Some(self.pin()) {
            return Err(NativeError::new(
                codes::OC_GENERATION_MISMATCH,
                "OpenCode launch evidence changed",
            ));
        }
        Ok(())
    }
}

impl NativeHub {
    pub(crate) fn launch_plan(
        &self,
        service: &ServiceDescriptor,
        registration: String,
    ) -> Result<Launch, NativeError> {
        if service.explicit {
            return Err(unverified());
        }
        let path = self.launch_program()?;
        if !path.is_absolute() {
            return Err(unverified());
        }
        let program = path.canonicalize().map_err(|_| unverified())?;
        let bin = program
            .to_str()
            .filter(|s| !s.contains(['\r', '\n']))
            .ok_or_else(unverified)?;
        let before = std::fs::metadata(&program).map_err(|_| unverified())?;
        let version = resume::probe_opencode_version(bin).map_err(|_| unverified())?;
        if version != service.version {
            return Err(NativeError::new(
                codes::OC_VERSION_MISMATCH,
                "OpenCode launch and registered service versions differ",
            ));
        }
        #[cfg(target_os = "macos")]
        let digest = super::macos_process::sha256_file_hex(&program).ok_or_else(unverified)?;
        #[cfg(not(target_os = "macos"))]
        let digest = String::new();
        let after = std::fs::metadata(&program).map_err(|_| unverified())?;
        if before.modified().ok() != after.modified().ok()
            || before.len() != after.len()
            || path.canonicalize().ok().as_ref() != Some(&program)
        {
            return Err(unverified());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (
                before.dev(),
                before.ino(),
                before.ctime(),
                before.ctime_nsec(),
            ) != (after.dev(), after.ino(), after.ctime(), after.ctime_nsec())
            {
                return Err(unverified());
            }
        }
        let plan = Launch {
            entry: path,
            program,
            digest,
            registration,
            managed_env: None,
            creation: None,
        };
        if version == resume::OPENCODE_ANCHORED_VERSION {
            resume::preflight_resume_env_dir().map_err(|_| {
                NativeError::new(
                    codes::OC_RUNTIME_UNVERIFIED,
                    "OpenCode credential directory is unsafe",
                )
            })?;
            return Ok(plan);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if version == MANAGED_SESSION_BUILD {
            let (creation, env) =
                managed_evidence(self, service, &plan.program, self.registration_file())?;
            return Ok(Launch {
                managed_env: Some(env),
                creation: Some(creation),
                ..plan
            });
        }
        Err(NativeError::new(
            codes::OC_VERSION_MISMATCH,
            "OpenCode launch form has not been verified for this build",
        ))
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn managed_evidence(
    hub: &NativeHub,
    service: &ServiceDescriptor,
    program: &std::path::Path,
    registration: &std::path::Path,
) -> Result<(u64, Vec<(String, String)>), NativeError> {
    use super::macos_process::{process_argv, process_creation, process_executable_path};
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pid = service.runtime.pid;
    let creation = process_creation(pid).ok_or_else(unverified)?;
    let argv = process_argv(pid).map_err(|_| unverified())?;
    // 同路径的替换文件不能为已经运行的旧镜像代签。
    use std::os::unix::fs::MetadataExt;
    let image = program.metadata().map_err(|_| unverified())?;
    let changed_us = i128::from(image.ctime()) * 1_000_000 + i128::from(image.ctime_nsec()) / 1000;
    if changed_us > i128::from(creation) {
        return Err(unverified());
    }
    if !hub.launch_service_is_unique(pid)
        || creation / 1_000_000 * 1000 != service.runtime.started_at_ms as u64
        || process_executable_path(pid)
            .and_then(|p| p.canonicalize().ok())
            .as_deref()
            != Some(program)
        || argv
            .get(1..)
            .is_none_or(|args| args != ["serve", "--service"])
        || super::discovery::production_input().state_file != registration
    {
        return Err(unverified());
    }
    let mut system = System::new();
    let id = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[id]),
        true,
        ProcessRefreshKind::nothing().with_environ(UpdateKind::Always),
    );
    let env = system.process(id).ok_or_else(unverified)?.environ();
    let roots = managed_roots(env, |key| std::env::var_os(key))?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".config")))
        .ok_or_else(unverified)?
        .join("opencode");
    use crate::monitor::opencode_tui_observer_install::{plugin_asset, status_at, InstallStatus};
    if status_at(&config, plugin_asset().1.as_bytes()) != Ok(InstallStatus::Current) {
        return Err(NativeError::new(
            codes::OC_RUNTIME_UNVERIFIED,
            "OpenCode route observer is missing or outdated",
        ));
    }
    if process_creation(pid) != Some(creation) {
        return Err(unverified());
    }
    Ok((creation, roots))
}

#[cfg(target_os = "macos")]
fn managed_roots(
    env: &[std::ffi::OsString],
    current: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<Vec<(String, String)>, NativeError> {
    let mut roots = Vec::new();
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "TMPDIR",
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_SERVER",
        "OPENCODE_PASSWORD",
        "OPENCODE_SERVER_PASSWORD",
    ] {
        let mut values = env
            .iter()
            .filter_map(|v| v.to_str()?.split_once('='))
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v);
        let actual = values.next();
        let own = current(key);
        if values.next().is_some()
            || actual.map(std::ffi::OsStr::new) != own.as_deref()
            || (key == "HOME" && actual.is_none())
        {
            return Err(unverified());
        }
        if let Some(value) = actual {
            if key.starts_with("OPENCODE_")
                || !std::path::Path::new(value).is_absolute()
                || value.contains(['\n', '\r'])
            {
                return Err(unverified());
            }
            roots.push((key.to_owned(), value.to_owned()));
        }
    }
    Ok(roots)
}

// 真实内核创建代际和回环端点证据。Intel 单测复用相同接收者核验，
// 正式构建仅 ARM 已实测的版本允许走这条托管创建客户端。
#[cfg(all(target_os = "macos", any(target_arch = "aarch64", test)))]
fn managed_peer(
    service: &ServiceDescriptor,
) -> Result<super::platform_target::VerifiedPeer, NativeError> {
    let pid = service.runtime.pid;
    let creation = super::macos_process::process_creation(pid).ok_or_else(unverified)?;
    let address = std::net::SocketAddr::new(
        service
            .endpoint
            .host_str()
            .and_then(|h| h.trim_matches(['[', ']']).parse().ok())
            .ok_or_else(unverified)?,
        service.endpoint.port().ok_or_else(unverified)?,
    );
    if service.explicit
        || creation / 1_000_000 * 1000 != service.runtime.started_at_ms as u64
        || !address.ip().is_loopback()
    {
        return Err(unverified());
    }
    Ok(super::platform_target::VerifiedPeer {
        address,
        pid,
        creation,
    })
}

/// 单测夹具原登记的真实接收者，精确 URL、服务代际及凭据摘要独立冻结。
#[cfg(all(test, target_os = "macos"))]
pub(crate) struct ScopeFixtureClientPin {
    runtime: super::types::RuntimeKey,
    peer: super::platform_target::VerifiedPeer,
    endpoint: reqwest::Url,
    credential_sha256: [u8; 32],
}

/// 仅本合成创建夹具显式使用：冻结原登记的真实接收者，不能给其他 Hub/服务放行。
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn pin_scope_fixture_client_for_tests(
    hub: &NativeHub,
    service: &ServiceDescriptor,
) -> Result<(), NativeError> {
    if service.version != MANAGED_SESSION_BUILD {
        return Err(unverified());
    }
    hub.pin_scope_fixture_lifecycle_peer_for_tests(ScopeFixtureClientPin {
        runtime: service.runtime.clone(),
        peer: managed_peer(service)?,
        endpoint: service.endpoint.clone(),
        credential_sha256: Sha256::digest(service.password.as_bytes()).into(),
    });
    Ok(())
}

/// 创建入口与原交付观察消费本 Hub 的单测接缝。正式构建原样调用 client。
pub(crate) fn client_for_hub(
    hub: &NativeHub,
    service: &ServiceDescriptor,
) -> Result<NativeClient, NativeError> {
    #[cfg(all(test, target_os = "macos"))]
    if let Some(pin) = hub.scope_fixture_lifecycle_peer_for_tests() {
        let current_credential: [u8; 32] = Sha256::digest(service.password.as_bytes()).into();
        if service.version != MANAGED_SESSION_BUILD
            || service.runtime != pin.runtime
            || service.endpoint != pin.endpoint
            || current_credential != pin.credential_sha256
        {
            return Err(unverified());
        }
        let peer = managed_peer(service)?;
        if peer != pin.peer {
            return Err(unverified());
        }
        return NativeClient::new_windows_at(service.clone(), peer);
    }
    let _ = hub;
    client(service)
}

/// 只对已有实证的普通形态使用已核实的 TCP 接收者。旧显式形态继续采用原单连接。
pub(crate) fn client(service: &ServiceDescriptor) -> Result<NativeClient, NativeError> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if service.version == MANAGED_SESSION_BUILD {
        return NativeClient::new_windows_at(service.clone(), managed_peer(service)?);
    }
    NativeClient::for_create(service.clone())
}

/// 实际创建体的两个嵌套对象各传一个字符串，未理解的额外限制保守拒绝。
#[cfg(target_os = "macos")]
fn known_schema_keys(schema: &serde_json::Value, allowed: &[&str]) -> bool {
    schema.as_object().is_some_and(|fields| {
        fields.keys().all(|key| {
            matches!(
                key.as_str(),
                "description" | "title" | "default" | "example" | "examples"
            ) || allowed.contains(&key.as_str())
        })
    })
}

#[cfg(target_os = "macos")]
fn accepts_session_string(schema: &serde_json::Value, sid: bool) -> bool {
    // 固定标题和随机 SID 不接受未证明的限制。仅已知 ^ses 同时覆盖预留 SID 与原会话。
    schema["type"] == "string"
        && known_schema_keys(schema, &["type", "pattern"])
        && schema.get("pattern").is_none_or(|p| sid && p == "^ses")
}

#[cfg(target_os = "macos")]
fn accepts_single_string(doc: &serde_json::Value, object: &serde_json::Value, key: &str) -> bool {
    use super::contract::resolve;
    if object.get("properties").is_some_and(|p| !p.is_object())
        || object.get("required").is_some_and(|r| {
            r.as_array()
                .is_none_or(|items| items.iter().any(|name| name != key))
        })
        || !known_schema_keys(
            object,
            &[
                "type",
                "properties",
                "required",
                "additionalProperties",
                "minProperties",
                "maxProperties",
            ],
        )
        || object
            .get("minProperties")
            .is_some_and(|n| n.as_u64().is_none_or(|n| n > 1))
        || object
            .get("maxProperties")
            .is_some_and(|n| n.as_u64().is_none_or(|n| n < 1))
    {
        return false;
    }
    let property = object.get("properties").and_then(|p| p.get(key));
    let schema = match property.or_else(|| object.get("additionalProperties")) {
        None | Some(serde_json::Value::Bool(true)) => return key == "tuvisCreateRequest",
        Some(v) => v,
    };
    !super::contract::schema_ref_has_constraints(schema)
        && resolve(doc, schema).is_some_and(|s| accepts_session_string(s, false))
}

#[cfg(target_os = "macos")]
fn supports_session(doc: &serde_json::Value, create: bool) -> bool {
    use super::contract::{
        operation, request_schema, resolve, schema_property, success_json_schema,
    };
    let check = || -> Option<()> {
        let detail = operation(doc, "/api/session/{sessionID}", "get")?;
        let params = detail.get("parameters")?.as_array()?;
        let mut session_params = params
            .iter()
            .filter(|p| p["name"] == "sessionID" && p["in"] == "path");
        let path = session_params.next()?;
        let path_schema = path.get("schema")?;
        if session_params.next().is_some()
            || path["required"] != true
            || !known_schema_keys(path, &["name", "in", "required", "schema"])
            || super::contract::schema_ref_has_constraints(path_schema)
            || !accepts_session_string(resolve(doc, path_schema)?, true)
            || params.iter().any(|p| {
                p.get("$ref").is_some()
                    || (p["required"] == true && (p["name"] != "sessionID" || p["in"] != "path"))
            })
        {
            return None;
        }
        for route in ["/api/session/{sessionID}", "/api/session"]
            .into_iter()
            .take(if create { 2 } else { 1 })
        {
            let item = &doc["paths"][route];
            if item.get("$ref").is_some()
                || item
                    .get("parameters")
                    .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
            {
                return None;
            }
        }
        let response = |op| {
            let info = schema_property(doc, success_json_schema(op)?, "data")?;
            let location = schema_property(doc, info, "location")?;
            if schema_property(doc, info, "id")?["type"] != "string"
                || schema_property(doc, info, "projectID")?["type"] != "string"
                || !info["required"]
                    .as_array()?
                    .iter()
                    .any(|key| key == "projectID")
                || schema_property(doc, location, "directory")?["type"] != "string"
            {
                return None;
            }
            if create && schema_property(doc, info, "metadata")?["type"] != "object" {
                return None;
            }
            Some(())
        };
        response(detail)?;
        if create {
            let op = operation(doc, "/api/session", "post")?;
            response(op)?;
            let raw = request_schema(op)?;
            if super::contract::schema_ref_has_constraints(raw)
                || op["requestBody"].get("$ref").is_some()
            {
                return None;
            }
            let schema = resolve(doc, raw)?;
            if schema["type"] != "object"
                || !known_schema_keys(
                    schema,
                    &[
                        "type",
                        "properties",
                        "required",
                        "additionalProperties",
                        "minProperties",
                        "maxProperties",
                    ],
                )
                || schema
                    .get("minProperties")
                    .is_some_and(|v| v.as_u64().is_none_or(|n| n > 4))
                || schema
                    .get("maxProperties")
                    .is_some_and(|v| v.as_u64().is_none_or(|n| n < 4))
            {
                return None;
            }
            let supported = ["id", "title", "location", "metadata"];
            if schema.get("required").is_some_and(|r| {
                r.as_array().is_none_or(|v| {
                    v.iter()
                        .any(|s| !s.as_str().is_some_and(|s| supported.contains(&s)))
                })
            }) || op.get("parameters").is_some_and(|p| {
                p.as_array().is_none_or(|ps| {
                    ps.iter()
                        .any(|p| p.get("$ref").is_some() || p["required"] == true)
                })
            }) {
                return None;
            }
            for key in supported {
                let raw = schema.get("properties")?.get(key)?;
                if super::contract::schema_ref_has_constraints(raw) {
                    return None;
                }
                let prop = resolve(doc, raw)?;
                let ty = if matches!(key, "id" | "title") {
                    "string"
                } else {
                    "object"
                };
                // anyOf 只约束自身分支。同级约束仍须同时满足，不能解开后丢弃。
                if prop.get("anyOf").is_some() && !known_schema_keys(prop, &["anyOf"]) {
                    return None;
                }
                let variants = prop
                    .get("anyOf")
                    .and_then(|v| v.as_array())
                    .map(Vec::as_slice)
                    .unwrap_or(std::slice::from_ref(prop));
                let part = variants
                    .iter()
                    .filter(|p| !super::contract::schema_ref_has_constraints(p))
                    .filter_map(|p| resolve(doc, p))
                    .find(|p| p["type"] == ty)?;
                if ty == "string" && !accepts_session_string(part, key == "id") {
                    return None;
                }
                if key == "location" && !accepts_single_string(doc, part, "directory") {
                    return None;
                }
                if key == "metadata" && !accepts_single_string(doc, part, "tuvisCreateRequest") {
                    return None;
                }
            }
        }
        Some(())
    };
    check().is_some()
}

pub(crate) struct CreateChannel {
    client: NativeClient,
    #[cfg(target_os = "macos")]
    prepared: Option<super::client::WindowsWriteConnection>,
}

impl CreateChannel {
    pub(crate) async fn prepare(
        client: NativeClient,
        service: &ServiceDescriptor,
        launch: &Launch,
    ) -> Result<Self, NativeError> {
        #[cfg(target_os = "macos")]
        let prepared = if launch.managed_env.is_some() {
            let (connection, doc) = client.prepare_windows_write_with_contract(service).await?;
            if !supports_session(&doc, true) {
                return Err(NativeError::new(
                    codes::OC_COMMAND_UNSUPPORTED,
                    "OpenCode cannot verify the requested session creation contract",
                ));
            }
            launch.verify_peer(&client)?;
            Some(connection)
        } else {
            None
        };
        #[cfg(not(target_os = "macos"))]
        let _ = (service, launch);
        Ok(Self {
            client,
            #[cfg(target_os = "macos")]
            prepared,
        })
    }

    pub(crate) async fn create(
        mut self,
        body: &serde_json::Value,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> (
        NativeClient,
        Result<super::client::NativeWriteReply, NativeError>,
    ) {
        let reply = self.send_once(body, check).await;
        (self.client, reply)
    }

    async fn send_once(
        &mut self,
        body: &serde_json::Value,
        check: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<super::client::NativeWriteReply, NativeError> {
        #[cfg(target_os = "macos")]
        if let Some(prepared) = self.prepared.take() {
            return self
                .client
                .create_and_retain_connection(prepared, body, check)
                .await;
        }
        check()?;
        self.client.write_once("/api/session", body).await
    }
}

pub(crate) async fn verify_restore_contract(client: &NativeClient) -> Result<(), NativeError> {
    #[cfg(target_os = "macos")]
    if client.verified_peer().is_some()
        && !supports_session(&client.read_json("/openapi.json", &[]).await?, false)
    {
        return Err(unverified());
    }
    #[cfg(not(target_os = "macos"))]
    let _ = client;
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
fn incompatible_create_contract(case: &str) -> serde_json::Value {
    let mut doc: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/opencode-native/session-lifecycle-2.6.6.json"
    ))
    .unwrap();
    let schema = &mut doc["paths"]["/api/session"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"];
    match case {
        "title" => schema["properties"]["title"]["anyOf"][0]["maxLength"] = serde_json::json!(1),
        "id" => doc["components"]["schemas"]["Session.ID"]["pattern"] = serde_json::json!("^other"),
        "project" => {
            doc["components"]["schemas"]["Session.Info"]["required"] =
                serde_json::json!(["id", "location"])
        }
        "root" => schema["maxProperties"] = serde_json::json!(3),
        "path" => {
            doc["paths"]["/api/session/{sessionID}"]["get"]["parameters"][0]["schema"] =
                serde_json::json!({"type":"string","enum":["unrelated"]})
        }
        _ => unreachable!(),
    }
    doc
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn r3_location_requires_project_contract() {
        let mut doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/session-lifecycle-2.6.6.json"
        ))
        .unwrap();
        for create in [true, false] {
            assert!(supports_session(&doc, create));
        }
        let info = &mut doc["components"]["schemas"]["Session.Info"];
        info["required"] = json!(["id", "location"]);
        for create in [true, false] {
            assert!(
                !supports_session(&doc, create),
                "optional projectID accepted"
            );
        }
        doc["components"]["schemas"]["Session.Info"]["required"] =
            json!(["id", "location", "projectID"]);
        doc["components"]["schemas"]["Session.Info"]["properties"]["projectID"] =
            json!({"type":"integer"});
        for create in [true, false] {
            assert!(!supports_session(&doc, create), "wrong projectID accepted");
        }
    }
    #[test]
    fn r3_create_restore_requires_readable_sole_registered_service() {
        use super::super::projection::sole_service_is;
        assert!(sole_service_is(&[7], false, 7));
        for (pids, unreadable) in [
            (vec![], false),
            (vec![8], false),
            (vec![7, 8], false),
            (vec![7], true),
        ] {
            assert!(!sole_service_is(&pids, unreadable, 7));
        }
    }

    #[test]
    fn r3_create_restore_contract_separates_creation_from_history() {
        // 本机 2.6.6 脱敏 OpenAPI 的两个操作及所需字段，保留原引用、必选项及可空结构。
        let current: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/session-lifecycle-2.6.6.json"
        ))
        .unwrap();
        assert!(supports_session(&current, true));
        assert!(supports_session(&current, false));
        let doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/product-openapi-2.2.5.json"
        ))
        .unwrap();
        assert!(supports_session(&doc, true));
        assert!(supports_session(&doc, false));
        for field in ["id", "title", "location", "metadata"] {
            let mut missing = doc.clone();
            missing["paths"]["/api/session"]["post"]["requestBody"]["content"]["application/json"]
                ["schema"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(!supports_session(&missing, true), "{field}");
            assert!(supports_session(&missing, false));
        }
        let mut unsupported = doc.clone();
        unsupported["paths"]["/api/session"]["post"]["requestBody"]["content"]
            ["application/json"]["schema"]["required"] = json!(["other"]);
        assert!(!supports_session(&unsupported, true));
        let mut no_location = doc;
        no_location["components"]["schemas"]["Location.PublicRef"]["properties"]["directory"] =
            json!({"type":"boolean"});
        assert!(!supports_session(&no_location, true));
        assert!(!supports_session(&no_location, false));
    }

    #[test]
    fn r3_create_restore_joint_rejects_constrained_request_and_path() {
        for case in ["title", "id", "root", "path", "project"] {
            let doc = incompatible_create_contract(case);
            assert!(!supports_session(&doc, true), "{case}");
            if matches!(case, "title" | "root") {
                assert!(supports_session(&doc, false));
            }
        }
    }

    #[test]
    fn r3_create_restore_f2_anyof_sibling_constraints_do_not_disappear() {
        let source: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/session-lifecycle-2.6.6.json"
        ))
        .unwrap();
        for (field, key, value) in [
            ("location", "required", json!(["workspace"])),
            ("metadata", "additionalProperties", json!({"type":"number"})),
            ("title", "maxLength", json!(1)),
        ] {
            let mut doc = source.clone();
            doc["paths"]["/api/session"]["post"]["requestBody"]["content"]["application/json"]
                ["schema"]["properties"][field][key] = value;
            assert!(!supports_session(&doc, true), "{field}/{key}");
            assert!(supports_session(&doc, false));
        }
    }

    #[test]
    fn r3_create_restore_f1_nested_location_constraint() {
        let mut doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/session-lifecycle-2.6.6.json"
        ))
        .unwrap();
        doc["components"]["schemas"]["Location.PublicRef"]["required"] =
            json!(["directory", "workspace"]);
        assert!(!supports_session(&doc, true));
        assert!(supports_session(&doc, false));
    }

    #[test]
    fn r3_create_restore_f1_metadata_must_accept_correlation_string() {
        let mut doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/session-lifecycle-2.6.6.json"
        ))
        .unwrap();
        doc["components"]["schemas"]["Session.Metadata"]["additionalProperties"] =
            json!({"type":"number"});
        assert!(!supports_session(&doc, true));
        assert!(supports_session(&doc, false));
    }

    #[test]
    fn r3_create_restore_rejects_cross_root_and_explicit_credentials() {
        let own = |k: &str| match k {
            "HOME" => Some("/isolated/home".into()),
            "XDG_CONFIG_HOME" => Some("/isolated/config".into()),
            _ => None,
        };
        let root = vec![
            "HOME=/isolated/home".into(),
            "XDG_CONFIG_HOME=/isolated/config".into(),
        ];
        assert_eq!(managed_roots(&root, own).unwrap().len(), 2);
        for v in [
            "OPENCODE_PASSWORD=fixture",
            "XDG_CONFIG_HOME=/other",
            "OPENCODE_CONFIG_DIR=/other",
            "OPENCODE_SERVER=http://127.0.0.1:1",
        ] {
            let mut env = root.clone();
            env.push(v.into());
            assert!(managed_roots(&env, own).is_err());
        }
        assert!(managed_roots(&[], own).is_err());
    }

    #[test]
    fn r3_create_restore_freezes_actual_shape_program_and_raw_generation() {
        let plan = Launch {
            entry: "/isolated/alias".into(),
            program: "/isolated/opencode".into(),
            digest: "a".repeat(64),
            managed_env: Some(vec![("HOME".into(), "/isolated/home".into())]),
            creation: Some(1000001),
            registration: "r".into(),
        };
        let pin = Some(plan.pin());
        assert!(plan.verify_pin(pin).is_ok());
        for changed in [
            Launch {
                managed_env: None,
                ..plan.clone()
            },
            Launch {
                creation: Some(1000002),
                ..plan.clone()
            },
            Launch {
                program: "/other".into(),
                ..plan.clone()
            },
            Launch {
                digest: "b".repeat(64),
                ..plan.clone()
            },
            Launch {
                registration: "s".into(),
                ..plan.clone()
            },
        ] {
            assert!(changed.verify_pin(pin).is_err());
        }
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
async fn r3_create_restore_managed_service_uses_same_verified_connection() {
    use crate::monitor::opencode_tui_observer_install::{install_at, plugin_asset};
    use crate::remote::pairing::DeviceStore;
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        sync::Arc,
    };
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-native");
    let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let Some(root) = std::env::var_os("TUVIS_R3_LAUNCH_CHILD") else {
        let root = temp.path();
        let program = root.join("opencode");
        assert!(Command::new("/usr/bin/cc")
            .arg(fixtures.join("lifecycle-service.c"))
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap()
            .success());
        let mut child = Command::new(std::env::current_exe().unwrap());
        for (key, dir) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("TMPDIR", "tmp"),
        ] {
            std::fs::create_dir(root.join(dir)).unwrap();
            child.env(key, root.join(dir));
        }
        let test_name = "services::opencode_native::lifecycle::r3_create_restore_managed_service_uses_same_verified_connection";
        child
            .env_remove("TUVIS_R3_DROP_AFTER_POST")
            .env_remove("TUVIS_R3_BAD_CREATE");
        let status = child
            .env("TUVIS_R3_LAUNCH_CHILD", root)
            .args(["--exact", test_name, "--nocapture"])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(root.join("verified").is_file(), "子测试必须实际执行");
        assert!(child
            .env("TUVIS_R3_DROP_AFTER_POST", "1")
            .status()
            .unwrap()
            .success());
        assert!(root.join("rebound").is_file(), "必须实际核验同端口换代");
        child.env_remove("TUVIS_R3_DROP_AFTER_POST");
        for case in ["title", "id", "root", "path", "project"] {
            assert!(
                child
                    .env("TUVIS_R3_BAD_CREATE", case)
                    .status()
                    .unwrap()
                    .success(),
                "{case}"
            );
            assert!(root.join(case).is_file());
        }
        return;
    };
    let root = PathBuf::from(root);
    assert_eq!(root.join("home"), std::env::var_os("HOME").unwrap());
    let program = root.join("opencode");
    install_at(&root.join("config/opencode"), plugin_asset().1.as_bytes()).unwrap();
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let invalid = std::env::var("TUVIS_R3_BAD_CREATE").ok();
    if let Some(case) = &invalid {
        let doc = incompatible_create_contract(case);
        std::fs::write(root.join("session-lifecycle-2.6.6.json"), doc.to_string()).unwrap();
    }
    let mut child = Child(
        Command::new(&program)
            .current_dir(if invalid.is_some() { &root } else { &fixtures })
            .args(["serve", "--service"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let pid = child.0.id();
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = line.trim().parse::<u16>().unwrap();
    let input = super::discovery::production_input();
    assert_eq!(input.state_file, root.join("state/opencode/service.json"));
    std::fs::create_dir_all(input.state_file.parent().unwrap()).unwrap();
    let registration = serde_json::json!({
        "id":"fixture","url":format!("http://127.0.0.1:{port}"),
        "pid":pid, "password":"fixture","version":"2.6.6"
    });
    std::fs::write(&input.state_file, registration.to_string()).unwrap();
    let hub = NativeHub::with_sources(
        DeviceStore::memory(),
        input,
        Arc::new(|pid| {
            super::macos_process::process_creation(pid).map(|us| (us / 1_000_000 * 1000) as i64)
        }),
        Some(Arc::new(|_| false)),
        None,
    );
    hub.restrict_launch_pids(vec![pid]);
    hub.set_launch_fixture(program.clone());
    let service = hub.discover_create_service(&root).unwrap();
    let registration = hub.verify_create_generation(&root, &service).unwrap();
    let launch = hub.launch_plan(&service, registration.clone()).unwrap();
    assert!(launch.managed_env.is_some());
    assert_eq!(launch.program, program.canonicalize().unwrap());
    if let Some(case) = invalid {
        let project = root.join("must-not-create");
        use crate::remote::{
            opencode_native::{native_create_session, NativeCreateReq},
            pairing::{persist_device, NewDevice},
            server::{test_remote_state_with_native_hub, OpenCodeLifecycleListener},
        };
        let token = hub.reserve_http_bound_token();
        assert!(hub.publish_http_listener_once(token));
        let st = Arc::new(test_remote_state_with_native_hub(Arc::new(hub)));
        st.store.with(|conn| {
            persist_device(
                conn,
                &NewDevice {
                    id: "fixture".into(),
                    name: "fixture".into(),
                    ua: "stub".into(),
                    origin_ip: "127.0.0.1".into(),
                    via: "lan".into(),
                    paired_at: chrono::Utc::now().timestamp_millis(),
                },
            )
            .unwrap()
        });
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            "mam_device=fixture".parse().unwrap(),
        );
        let response = Box::pin(native_create_session(
            axum::extract::State(st),
            headers,
            Some(axum::Extension(OpenCodeLifecycleListener(token))),
            axum::Json(NativeCreateReq {
                request_id: "a2".repeat(16),
                directory: project.to_string_lossy().into(),
                first_sentence: None,
            }),
        ))
        .await;
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(
            body.contains(codes::OC_COMMAND_UNSUPPORTED),
            "{case} {body}"
        );
        assert!(!project.exists());
        // 让运行时处理连接回收，夹具必须确实读到 EOF，收到任一请求字节都失败。
        let status = tokio::task::spawn_blocking(move || child.0.wait().unwrap())
            .await
            .unwrap();
        assert!(status.success(), "契约拒绝后不得向服务发送 POST: {status}");
        std::fs::write(root.join(case), b"ok").unwrap();
        return;
    }
    let input_file = hub.registration_file().to_owned();
    let directory = crate::inject::create_path::validate_existing(root.to_str().unwrap()).unwrap();
    let prepare = |plan: &Launch| {
        resume::prepare_created_opencode_terminal(
            "ses_history",
            &service,
            &directory,
            &input_file,
            &registration,
            plan,
            71,
        )
        .unwrap()
    };
    let managed = prepare(&launch);
    assert!(managed.env_secret.is_none());
    assert!(managed.macos_payload.ends_with(" --session ses_history"));
    assert!(managed.macos_payload.contains("/usr/bin/env -i "));
    assert!(!managed.macos_payload.contains("--server"));
    assert!(!managed.macos_payload.contains("OPENCODE_PASSWORD"));
    assert_eq!(
        managed.effect_sig,
        format!("{} --session ses_history", launch.program.display())
    );
    // 沙箱不授予 /bin/ps 权限，单独执行模板的 env + sh + exec 交付部分；
    // 前面的目录、程序和登记守卫仍由实机链自行执行，测试不冒充完整 GUI 验收。
    let (_, command) = managed
        .macos_payload
        .split_once(" && /usr/bin/env -i ")
        .unwrap();
    let mut direct = Child(
        Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("/usr/bin/env -i {command}"))
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut pid_line = String::new();
    BufReader::new(direct.0.stdout.take().unwrap())
        .read_line(&mut pid_line)
        .unwrap();
    let direct_pid = pid_line
        .trim()
        .parse::<u32>()
        .expect("直接子程序必须收到关联值");
    let witness = delivery::Witness::new(
        &hub,
        launch.clone(),
        managed.windows_argv.clone().unwrap(),
        &service,
        71,
    )
    .unwrap();
    let creation = super::macos_process::process_creation(direct_pid).unwrap();
    assert!(witness.direct(direct_pid, creation, &directory, &service));
    assert!(!witness.direct(direct_pid, creation + 1, &directory, &service));
    let other = delivery::Witness::new(
        &hub,
        launch.clone(),
        managed.windows_argv.clone().unwrap(),
        &service,
        72,
    )
    .unwrap();
    assert!(!other.direct(direct_pid, creation, &directory, &service));
    let mut bad_argv = managed.windows_argv.clone().unwrap();
    bad_argv.push("--server".into());
    assert!(
        !delivery::Witness::new(&hub, launch.clone(), bad_argv, &service, 71)
            .unwrap()
            .direct(direct_pid, creation, &directory, &service)
    );
    use std::io::Write as _;
    direct.0.stdin.take().unwrap().write_all(b"x").unwrap();
    assert!(direct.0.wait().unwrap().success());
    // 同样的端点不改变旧显式模板与凭据来源。
    let explicit_template = prepare(&Launch {
        managed_env: None,
        creation: None,
        ..launch.clone()
    });
    assert!(explicit_template.env_secret.is_some());
    assert!(explicit_template.macos_payload.contains(" --server "));
    assert!(explicit_template
        .macos_payload
        .ends_with(" --session ses_history"));
    let explicit = ServiceDescriptor {
        explicit: true,
        ..service.clone()
    };
    assert!(hub.launch_plan(&explicit, registration.clone()).is_err());
    let wrong_version = ServiceDescriptor {
        version: "2.6.7".into(),
        ..service.clone()
    };
    assert!(hub
        .launch_plan(&wrong_version, registration.clone())
        .is_err());
    // 两条真实准备链走固定 spawner。交付结果不明时不触发 iTerm 备用通道，
    // 无原生观察的 GET 和创建重查均不能认领其它同 SID 窗。
    let hub = Arc::new(hub);
    crate::inject::restore_pending::exercise_first_guard(
        &hub,
        &service,
        &directory,
        &launch,
        |sid, competing| {
            delivery::first_fixture(&hub, &service, &directory, launch.clone(), sid, competing)
        },
    );
    crate::inject::restore_pending::exercise_delivery_for_tests(
        &hub,
        &service,
        &directory,
        launch.pin(),
        &client(&service).unwrap(),
    );
    let channel = CreateChannel::prepare(client(&service).unwrap(), &service, &launch)
        .await
        .unwrap();
    let payload = serde_json::json!({
         "id":"ses_tuvis_0123456789abcdef0123456789abcdef","title":"New session",
         "location":{"directory":root},"metadata":{"tuvisCreateRequest":"0123456789abcdef0123456789abcdef"}
    });
    let (client, reply) = channel
        .create(&payload, || {
            hub.launch_plan(&service, hub.verify_create_generation(&root, &service)?)?
                .verify_pin(Some(launch.pin()))
        })
        .await;
    let reply = reply.unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body.unwrap()["data"]["id"], payload["id"]);
    let path = format!("/api/session/{}", payload["id"].as_str().unwrap());
    if std::env::var_os("TUVIS_R3_DROP_AFTER_POST").is_some() {
        assert!(child.0.wait().unwrap().success());
        let replacement = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        replacement.set_nonblocking(true).unwrap();
        assert!(client.read_json(&path, &[]).await.is_err());
        assert!(client.read_json("/api/info", &[]).await.is_err());
        assert_eq!(
            replacement.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        std::fs::write(root.join("rebound"), b"ok").unwrap();
        return;
    }
    let session = client.read_json(&path, &[]).await.unwrap();
    assert_eq!(session["data"]["id"], payload["id"]);
    let pin = location::Location::capture(
        &client,
        &session,
        payload["id"].as_str().unwrap(),
        directory.path.as_str(),
        payload["metadata"]["tuvisCreateRequest"].as_str(),
    )
    .unwrap()
    .unwrap();
    assert!(pin.matches_scope(
        payload["id"].as_str().unwrap(),
        &directory.path,
        "project_fixture",
        launch.creation.unwrap()
    ));
    let info = client.read_json("/api/info", &[]).await.unwrap();
    super::discovery::verify_service_info(&info, &service).unwrap();
    assert!(child.0.wait().unwrap().success());
    std::fs::write(root.join("verified"), b"ok").unwrap();
}
