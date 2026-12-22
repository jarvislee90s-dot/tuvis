//! 无写 Antigravity 资源发现：全局/项目/插件/兼容线索分开，按真实实体去重。

use super::{stable_id, EntryRef, Scope, Source};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn skill_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("skill")
        .to_string()
}

fn read_skill_meta(path: &Path) -> (String, Option<String>) {
    let fallback = skill_name(path);
    let Ok(content) = std::fs::read_to_string(path.join("SKILL.md")) else {
        return (fallback, None);
    };
    let fm = content
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("---").map(|(a, _)| a))
        .unwrap_or("");
    let mut name = fallback;
    let mut desc = None;
    for line in fm.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("name:") {
            let v = v.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                name = v.to_string();
            }
        } else if let Some(v) = line.strip_prefix("description:") {
            let v = v.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                desc = Some(v.to_string());
            }
        }
    }
    (name, desc)
}

fn canonical_or_self(path: &Path) -> (PathBuf, bool) {
    if let Ok(real) = std::fs::canonicalize(path) {
        return (real, false);
    }
    // 断链也作为可见来源列出来，不导致整页失败。
    let broken = path.is_symlink();
    (path.to_path_buf(), broken)
}

fn add_dir_skill(
    entries: &mut Vec<(String, String, EntryRef, String, Option<String>, String)>,
    root: &Path,
    origin: &str,
    scope: Option<Scope>,
) {
    if !root.is_dir() {
        return;
    }
    let Ok(read) = std::fs::read_dir(root) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let name = skill_name(&path);
        // 跳过 `.DS_Store` 等隐藏条目及普通非目录文件（如 README），避免误扫为 Skill；断链仍保留诊断。
        if name.starts_with('.') && !(path.is_dir() && path.join("SKILL.md").is_file()) {
            continue;
        }
        if !path.is_dir() && !path.is_symlink() {
            continue;
        }
        let label = origin.to_string();
        let entry_id = stable_id("ag-entry", &format!("{origin}:{}", path.to_string_lossy()));
        let (real, broken) = canonical_or_self(&path);
        let (display_name, description) = if path.join("SKILL.md").is_file() && !broken {
            read_skill_meta(&path)
        } else {
            (name.clone(), None)
        };
        let entity_id = if broken {
            stable_id("ag-entity", &format!("broken:{}", path.to_string_lossy()))
        } else {
            stable_id("ag-entity", &real.to_string_lossy())
        };
        let revision = if broken {
            "broken".to_string()
        } else if path.join("SKILL.md").is_file() {
            super::file_digest(&path.join("SKILL.md"))
        } else {
            super::file_digest(&path)
        };
        entries.push((
            entity_id,
            display_name,
            EntryRef {
                id: entry_id,
                label,
                path: path.to_string_lossy().to_string(),
                scope,
                broken,
            },
            "skill".to_string(),
            scope.map(|s| s.as_str().to_string()),
            revision,
        ));
        // 保留 scope 语义在 origins 中；description 按实体取首个非空
        if let Some(d) = description {
            let _ = d; // 由调用方二次读取，避免此处结构膨胀
        }
    }
}

fn add_mcp_file(
    entries: &mut Vec<(String, String, EntryRef, String, Option<String>, String)>,
    path: &Path,
    origin: &str,
) {
    if !path.is_file() {
        return;
    }
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    if !content.starts_with('\u{feff}') && content.trim().is_empty() {
        return;
    }
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&content) else {
        // 损坏文件保留来源提示，但不回传原文。
        let entry_id = stable_id(
            "ag-entry",
            &format!("mcp-broken:{}", path.to_string_lossy()),
        );
        entries.push((
            stable_id("ag-entity", &format!("broken:{}", path.to_string_lossy())),
            format!(
                "{} (broken JSON)",
                path.file_name().unwrap_or_default().to_string_lossy()
            ),
            EntryRef {
                id: entry_id,
                label: origin.to_string(),
                path: path.to_string_lossy().to_string(),
                scope: None,
                broken: true,
            },
            "mcp".to_string(),
            None,
            "broken".to_string(),
        ));
        return;
    };
    let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) else {
        return;
    };
    for (name, value) in servers {
        let entry_id = stable_id(
            "ag-entry",
            &format!("mcp:{origin}:{}:{name}", path.to_string_lossy()),
        );
        let entity_id = stable_id(
            "ag-entity",
            &format!("mcp:{}:{name}", path.to_string_lossy()),
        );
        let revision = super::file_digest(path);
        let disabled = value
            .get("disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        entries.push((
            entity_id,
            name.clone(),
            EntryRef {
                id: entry_id,
                label: if disabled {
                    format!("{origin} (disabled)")
                } else {
                    origin.to_string()
                },
                path: path.to_string_lossy().to_string(),
                scope: None,
                broken: false,
            },
            "mcp".to_string(),
            None,
            revision,
        ));
    }
}

fn add_named_files(
    entries: &mut Vec<(String, String, EntryRef, String, Option<String>, String)>,
    root: &Path,
    kind: &str,
    origin: &str,
) {
    if !root.is_dir() {
        return;
    }
    let Ok(read) = std::fs::read_dir(root) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(".DS_Store") {
            continue;
        }
        let name = path
            .file_stem()
            .or_else(|| path.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("unnamed")
            .to_string();
        let entry_id = stable_id(
            "ag-entry",
            &format!("{kind}:{origin}:{}", path.to_string_lossy()),
        );
        entries.push((
            stable_id("ag-entity", &format!("{kind}:{}", path.to_string_lossy())),
            name,
            EntryRef {
                id: entry_id,
                label: origin.to_string(),
                path: path.to_string_lossy().to_string(),
                scope: None,
                broken: false,
            },
            kind.to_string(),
            None,
            super::file_digest(&path),
        ));
    }
}

fn add_plugin_roots(
    entries: &mut Vec<(String, String, EntryRef, String, Option<String>, String)>,
    root: &Path,
    origin: &str,
) {
    if !root.is_dir() {
        return;
    }
    let Ok(read) = std::fs::read_dir(root) else {
        return;
    };
    for entry in read.flatten() {
        let plugin = entry.path();
        if !plugin.is_dir() {
            continue;
        }
        let plugin_name = plugin
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("plugin")
            .to_string();
        let label = format!("{origin}:{plugin_name}");
        let entry_id = stable_id(
            "ag-entry",
            &format!("plugin:{label}:{}", plugin.to_string_lossy()),
        );
        entries.push((
            stable_id("ag-entity", &format!("plugin:{}", plugin.to_string_lossy())),
            plugin_name.clone(),
            EntryRef {
                id: entry_id,
                label: label.clone(),
                path: plugin.to_string_lossy().to_string(),
                scope: None,
                broken: false,
            },
            "plugin".to_string(),
            None,
            super::file_digest(&plugin),
        ));
        // 插件贡献的 Skill / MCP / Hooks 跟随来源只读展示。
        add_dir_skill(
            entries,
            &plugin.join("skills"),
            &format!("{label}:skill"),
            None,
        );
        add_mcp_file(
            entries,
            &plugin.join("mcp_config.json"),
            &format!("{label}:mcp"),
        );
        let hook = plugin.join("hooks.json");
        if hook.is_file() {
            let hid = stable_id(
                "ag-entry",
                &format!("hook:{label}:{}", hook.to_string_lossy()),
            );
            entries.push((
                stable_id("ag-entity", &format!("hook:{}", hook.to_string_lossy())),
                format!("{plugin_name}/hooks.json"),
                EntryRef {
                    id: hid,
                    label: format!("{label}:hook"),
                    path: hook.to_string_lossy().to_string(),
                    scope: None,
                    broken: false,
                },
                "hook".to_string(),
                None,
                super::file_digest(&hook),
            ));
        }
    }
}

/// 发现核心。只调用 read_dir/read_link/canonicalize/stat，不创建目录、不写文件。
pub fn discover(home: &Path, project: Option<&Path>) -> Result<Vec<Source>, String> {
    let mut raw: Vec<(String, String, EntryRef, String, Option<String>, String)> = Vec::new();

    // 1) 两端专属作用域目录（scope 保留在 EntryRef 与作用域字段）
    add_dir_skill(
        &mut raw,
        &Scope::Shared.dir(home),
        "shared",
        Some(Scope::Shared),
    );
    add_dir_skill(
        &mut raw,
        &Scope::CliOnly.dir(home),
        "cliOnly",
        Some(Scope::CliOnly),
    );
    // 2) 其他全局用户发现来源（只读、不归兔维斯管理）
    add_dir_skill(
        &mut raw,
        &home.join(".agents/skills"),
        "agents-shared",
        None,
    );
    add_dir_skill(
        &mut raw,
        &home.join(".gemini/skills"),
        "legacy-gemini",
        None,
    );
    // 3) 共享全局 MCP 与兼容线索（默认只管理 config/mcp_config.json）
    add_mcp_file(
        &mut raw,
        &home.join(".gemini/config/mcp_config.json"),
        "global-mcp",
    );
    add_mcp_file(
        &mut raw,
        &home.join(".gemini/settings.json"),
        "compat-gemini-settings",
    );
    add_mcp_file(
        &mut raw,
        &home.join(".gemini/antigravity/mcp_config.json"),
        "compat-antigravity-mcp",
    );
    add_mcp_file(
        &mut raw,
        &home.join(".gemini/antigravity-ide/mcp_config.json"),
        "compat-antigravity-ide-mcp",
    );
    // 4) 全局扩展资源
    add_plugin_roots(
        &mut raw,
        &home.join(".gemini/config/plugins"),
        "plugin:global",
    );
    add_named_files(
        &mut raw,
        &home.join(".gemini/config/rules"),
        "rule",
        "global",
    );
    add_named_files(
        &mut raw,
        &home.join(".gemini/config/agents"),
        "agent",
        "global",
    );
    let global_hooks = home.join(".gemini/config/hooks.json");
    if global_hooks.is_file() {
        raw.push((
            stable_id(
                "ag-entity",
                &format!("hook:{}", global_hooks.to_string_lossy()),
            ),
            "hooks.json".to_string(),
            EntryRef {
                id: stable_id(
                    "ag-entry",
                    &format!("hook:global:{}", global_hooks.to_string_lossy()),
                ),
                label: "global".into(),
                path: global_hooks.to_string_lossy().to_string(),
                scope: None,
                broken: false,
            },
            "hook".to_string(),
            None,
            super::file_digest(&global_hooks),
        ));
    }

    // 5) 用户明确选择的项目：只读该项目目录，不遍历全部项目。
    if let Some(project) = project {
        add_dir_skill(&mut raw, &project.join(".agents/skills"), "project", None);
        add_mcp_file(
            &mut raw,
            &project.join(".agents/mcp_config.json"),
            "project-mcp",
        );
        add_plugin_roots(&mut raw, &project.join(".agents/plugins"), "plugin:project");
        add_named_files(&mut raw, &project.join(".agents/rules"), "rule", "project");
        add_named_files(
            &mut raw,
            &project.join(".agents/agents"),
            "agent",
            "project",
        );
        let hooks = project.join(".agents/hooks.json");
        if hooks.is_file() {
            raw.push((
                stable_id("ag-entity", &format!("hook:{}", hooks.to_string_lossy())),
                "hooks.json".to_string(),
                EntryRef {
                    id: stable_id(
                        "ag-entry",
                        &format!("hook:project:{}", hooks.to_string_lossy()),
                    ),
                    label: "project".into(),
                    path: hooks.to_string_lossy().to_string(),
                    scope: None,
                    broken: false,
                },
                "hook".to_string(),
                None,
                super::file_digest(&hooks),
            ));
        }
    }

    // 合并同一实体多入口；同名不同实体保留冲突提示。
    let mut by_entity: BTreeMap<String, Source> = BTreeMap::new();
    for (entity_id, name, entry, kind, _scope_label, revision) in raw {
        let source = by_entity
            .entry(entity_id.clone())
            .or_insert_with(|| Source {
                id: entity_id.clone(),
                kind: kind.clone(),
                name: name.clone(),
                origin: entry.label.clone(),
                scope: entry.scope,
                managed: false,
                conflict: false,
                revision: revision.clone(),
                external_modified: false,
                pending_sync: false,
                deploy_missing: false,
                source_missing: false,
                source_unreadable: false,
                reload_required: false,
                description: None,
                origins: Vec::new(),
            });
        if source.origins.is_empty() {
            source.origin = entry.label.clone();
        }

        if source.scope.is_none() {
            source.scope = entry.scope;
        }
        // description 只在首次读取（避免重复打开）；由显示名即可识别来源。
        if source.name.is_empty() {
            source.name = name;
        }
        // 同实体不同入口的 scope 以 shared 优先（共享覆盖两端）。
        if source.scope == Some(Scope::CliOnly) && entry.scope == Some(Scope::Shared) {
            source.scope = Some(Scope::Shared);
        }
        if entry.label.contains("shared") || entry.label.contains("cliOnly") {
            if source.origin != entry.label {
                source.origin = entry.label.clone();
            }
        }
        source.origins.push(entry);
    }

    let mut sources: Vec<Source> = by_entity.into_values().collect();
    // conflict：同名同 kind 出现多个真实实体 / 多 MCP 文件同名服务。
    let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for s in &sources {
        *counts.entry((s.kind.clone(), s.name.clone())).or_default() += 1;
    }
    for s in &mut sources {
        if counts
            .get(&(s.kind.clone(), s.name.clone()))
            .copied()
            .unwrap_or(0)
            > 1
        {
            s.conflict = true;
        }
    }
    sources.sort_by(|a, b| {
        (a.kind.as_str(), a.name.as_str(), a.id.as_str()).cmp(&(
            b.kind.as_str(),
            b.name.as_str(),
            b.id.as_str(),
        ))
    });
    Ok(sources)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(dir: &Path, name: &str, desc: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\nbody"),
        )
        .unwrap();
    }

    fn tree_snapshot(root: &Path) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        fn walk(p: &Path, out: &mut Vec<(String, bool)>) {
            if let Ok(rd) = std::fs::read_dir(p) {
                for e in rd.flatten() {
                    let path = e.path();
                    let rel = path.strip_prefix(p).unwrap_or(&path);
                    out.push((rel.to_string_lossy().to_string(), path.is_dir()));
                    if path.is_dir() && !path.is_symlink() {
                        walk(&path, out);
                    }
                }
            }
        }
        walk(root, &mut out);
        out.sort();
        out
    }

    #[test]
    fn agy_discovery_empty_does_not_create_anything() {
        let root = tempfile::tempdir().unwrap();
        let before = tree_snapshot(root.path());
        let sources = discover(root.path(), None).unwrap();
        assert!(sources.is_empty());
        assert!(!root.path().join(".gemini").exists());
        assert_eq!(tree_snapshot(root.path()), before, "发现不得写盘");
    }

    #[test]
    fn agy_discovery_scope_dirs_and_no_app_only() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            Scope::Shared.dir(root.path()),
            root.path().join(".gemini/config/skills")
        );
        assert_eq!(
            Scope::CliOnly.dir(root.path()),
            root.path().join(".gemini/antigravity-cli/skills")
        );
        assert!(serde_json::from_str::<Scope>(r#""appOnly""#).is_err());
        assert!(!root.path().join(".gemini").exists());
    }

    #[test]
    fn agy_discovery_same_entity_two_entries_merges() {
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join(".gemini/config/skills/p0b-skill-a");
        write_skill(&shared, "p0b-skill-a", "shared entity");
        std::fs::create_dir_all(root.path().join(".gemini/antigravity-cli/skills")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            &shared,
            root.path()
                .join(".gemini/antigravity-cli/skills/p0b-skill-a"),
        )
        .unwrap();
        let sources = discover(root.path(), None).unwrap();
        let hits: Vec<_> = sources
            .iter()
            .filter(|s| s.kind == "skill" && s.name == "p0b-skill-a")
            .collect();
        assert_eq!(hits.len(), 1, "同实体多入口应合并为一条并展开来源");
        assert_eq!(hits[0].origins.len(), 2);
        assert!(!hits[0].conflict);
    }

    #[test]
    fn agy_discovery_same_name_different_entities_keeps_both_and_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join(".gemini/config/skills/dup");
        let b = root.path().join(".agents/skills/dup");
        write_skill(&a, "dup", "shared copy");
        write_skill(&b, "dup", "agents copy");
        let sources = discover(root.path(), None).unwrap();
        let hits: Vec<_> = sources
            .iter()
            .filter(|s| s.kind == "skill" && s.name == "dup")
            .collect();
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|s| s.conflict));
    }

    #[test]
    fn agy_discovery_broken_link_does_not_break_page() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(".gemini/config/skills");
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/no/such/path", dir.join("broken")).unwrap();
        let sources = discover(root.path(), None).unwrap();
        assert!(sources
            .iter()
            .any(|s| s.name == "broken" && s.origins[0].broken));
    }

    #[test]
    fn agy_discovery_project_x_and_y_isolated_by_explicit_project() {
        let root = tempfile::tempdir().unwrap();
        let x = root.path().join("project-x");
        let y = root.path().join("project-y");
        write_skill(&x.join(".agents/skills/x-only"), "x-only", "x");
        write_skill(&y.join(".agents/skills/y-only"), "y-only", "y");
        let sx = discover(root.path(), Some(&x)).unwrap();
        let sy = discover(root.path(), Some(&y)).unwrap();
        assert!(sx.iter().any(|s| s.name == "x-only"));
        assert!(!sx.iter().any(|s| s.name == "y-only"));
        assert!(sy.iter().any(|s| s.name == "y-only"));
        assert!(!sy.iter().any(|s| s.name == "x-only"));
    }

    #[test]
    fn agy_discovery_unknown_source_and_compat_mcp_are_listed_not_managed() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".gemini/antigravity")).unwrap();
        std::fs::write(
            root.path().join(".gemini/antigravity/mcp_config.json"),
            r#"{"mcpServers":{"compat-svc":{"command":"x"}}}"#,
        )
        .unwrap();
        let sources = discover(root.path(), None).unwrap();
        let m = sources.iter().find(|s| s.name == "compat-svc").unwrap();
        assert_eq!(m.kind, "mcp");
        assert!(!m.managed);
        assert!(m.origin.contains("compat"));
    }

    #[test]
    fn agy_discovery_skips_ds_store_and_plain_files() {
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join(".agents/skills");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join(".DS_Store"), b"junk").unwrap();
        std::fs::write(shared.join("README.md"), "not a skill dir").unwrap();
        write_skill(&shared.join("real-skill"), "real-skill", "ok");
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            root.path().join("missing-target"),
            shared.join("broken-link"),
        )
        .unwrap();

        let sources = discover(root.path(), None).unwrap();
        assert!(!sources.iter().any(|s| s.name == ".DS_Store"));
        assert!(!sources.iter().any(|s| s.name == "README.md"));
        assert!(sources.iter().any(|s| s.name == "real-skill"));
        #[cfg(unix)]
        assert!(sources
            .iter()
            .any(|s| s.name == "broken-link" && s.origins.iter().any(|o| o.broken)));
    }

    #[test]
    fn agy_discovery_named_files_skips_ds_store() {
        let root = tempfile::tempdir().unwrap();
        let rules_dir = root.path().join(".agents/rules");
        std::fs::create_dir_all(&rules_dir).unwrap();
        std::fs::write(rules_dir.join(".DS_Store"), b"junk").unwrap();
        std::fs::write(rules_dir.join("real-rule.md"), "# rule").unwrap();

        let mut entries = Vec::new();
        add_named_files(&mut entries, &rules_dir, "rule", "global");
        assert!(!entries
            .iter()
            .any(|(_, name, _, _, _, _)| name == ".DS_Store"));
        assert!(entries
            .iter()
            .any(|(_, name, _, _, _, _)| name == "real-rule"));
    }
}
