//! 父 libtest 使用本次 Cargo 编译报告定位独立真实服务镜像，不猜目标目录或选择外部路径。
use serde_json::Value;
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

// 旧 Intel libtest 镜像 403 MB，冷摘要 21.5 秒，超过 15 秒观察鲜度。
// 仅约束合成测试服务体积，不改变原生进程验收、摘要或生产时间预算。
pub(crate) const MAX_SCOPE_FIXTURE_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) fn executable_from_build(manifest: &Path, stdout: &[u8]) -> Result<PathBuf, String> {
    let manifest = manifest.canonicalize().map_err(|e| e.to_string())?;
    let source = manifest
        .parent()
        .unwrap()
        .join("src/main.rs")
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let same_path = |value: &Value, expected: &Path| {
        value
            .as_str()
            .and_then(|s| {
                let path = Path::new(s);
                if !path.is_absolute() {
                    return None;
                }
                path.canonicalize().ok()
            })
            .as_deref()
            == Some(expected)
    };
    let mut binaries = HashSet::new();
    let mut complete = false;
    for line in std::str::from_utf8(stdout)
        .map_err(|e| e.to_string())?
        .lines()
    {
        let event: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if event["reason"] == "build-finished" {
            complete = event["success"] == true;
        }
        if event["reason"] == "compiler-artifact"
            && event["target"]["name"] == "tuvis-opencode-scope-fixture"
            && event["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
            && same_path(&event["target"]["src_path"], &source)
            && event["profile"]["test"] == false
            && same_path(&event["manifest_path"], &manifest)
        {
            if let Some(path) = event["executable"].as_str() {
                if !Path::new(path).is_absolute() {
                    return Err("scope service executable path is not absolute".into());
                }
                binaries.insert(PathBuf::from(path));
            }
        }
    }
    if !complete || binaries.len() != 1 {
        return Err("missing unique current scope service executable".into());
    }
    let binary = binaries
        .into_iter()
        .next()
        .unwrap()
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let metadata = binary.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err("scope service executable is not an executable regular file".into());
    }
    let size = metadata.len();
    if size == 0 || size > MAX_SCOPE_FIXTURE_BYTES {
        return Err(format!("scope fixture is {size} bytes"));
    }
    Ok(binary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn only_current_unique_small_fixture_is_selected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let manifest = root.join("Cargo.toml");
        let source = root.join("src/main.rs");
        let image = root.join("fixture");
        fs::write(&manifest, "").unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(&source, "").unwrap();
        fs::write(&image, "synthetic metadata only").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o700)).unwrap();
        let valid = json!({
            "reason":"compiler-artifact","manifest_path":manifest,
            "target":{"name":"tuvis-opencode-scope-fixture","kind":["bin"],"src_path":source},
            "profile":{"test":false},"executable":image,
        });
        let success = json!({"reason":"build-finished","success":true});
        let choose = |records: &[Value]| {
            let stdout = records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            executable_from_build(&manifest, stdout.as_bytes())
        };
        assert_eq!(choose(&[valid.clone(), success.clone()]).unwrap(), image);
        assert!(choose(&[valid.clone()]).is_err());
        assert!(choose(&[
            valid.clone(),
            json!({"reason":"build-finished","success":false})
        ])
        .is_err());
        assert!(choose(&[success.clone()]).is_err());
        for (path, replacement) in [
            ("/manifest_path", json!("/tmp/foreign-manifest")),
            ("/target/src_path", json!("/tmp/foreign-source")),
            ("/target/name", json!("foreign-bin")),
            ("/target/kind", json!(["lib"])),
            ("/profile/test", json!(true)),
            ("/executable", json!(null)),
            ("/executable", json!("relative-image")),
            ("/executable", json!(root.join("no-file"))),
        ] {
            let mut wrong = valid.clone();
            *wrong.pointer_mut(path).unwrap() = replacement;
            assert!(choose(&[wrong, success.clone()]).is_err(), "{path}");
        }
        let mut duplicate = valid.clone();
        duplicate["executable"] = json!(root.join("other"));
        assert!(choose(&[valid.clone(), duplicate, success.clone()]).is_err());
        fs::set_permissions(&image, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(choose(&[valid.clone(), success.clone()]).is_err());
        fs::set_permissions(&image, fs::Permissions::from_mode(0o700)).unwrap();
        fs::File::options()
            .write(true)
            .open(&image)
            .unwrap()
            .set_len(MAX_SCOPE_FIXTURE_BYTES + 1)
            .unwrap();
        assert!(choose(&[valid.clone(), success]).is_err());
    }
}
