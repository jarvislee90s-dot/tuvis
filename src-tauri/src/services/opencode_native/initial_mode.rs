//! 仅为普通托管原窗证明「已经选择模式、尚未启动首轮」。不产生自然结束证据。
use super::*;
use crate::services::opencode_native::types::revision_digest;

pub(in crate::services::opencode_native) fn revision(base: String, proof: Option<&str>) -> String {
    match proof {
        None => base,
        Some(proof) => format!(
            "cap-v1-{}",
            revision_digest("oc-initial-mode-v1", &[&base, proof])
        ),
    }
}

fn unused(root: &Value) -> bool {
    let tokens = &root["tokens"];
    let cache = &tokens["cache"];
    tokens.as_object().is_some_and(|o| o.len() == 4)
        && cache.as_object().is_some_and(|o| o.len() == 2)
        && [
            &root["cost"],
            &tokens["input"],
            &tokens["output"],
            &tokens["reasoning"],
            &cache["read"],
            &cache["write"],
        ]
        .iter()
        .all(|v| v.as_f64() == Some(0.0))
}

fn history(root: &Value, sid: &str, rows: &[Value]) -> Option<String> {
    let time = &root["time"];
    let mut stamp = time["created"].as_i64().filter(|n| *n > 0)?;
    let updated = time["updated"].as_i64().filter(|n| *n >= stamp)?;
    let agent = root["agent"].as_str().filter(|a| agent_id_shape_ok(a))?;
    if !unused(root)
        || root["id"] != sid
        || !time["busy"].is_null()
        || !time["idle"].is_null()
        || !time["archived"].is_null()
        || ["outcome", "fork", "parentID", "revert", "error"]
            .iter()
            .any(|k| !root[*k].is_null())
        || rows.is_empty()
    {
        return None;
    }
    let mut ids = HashSet::new();
    let mut last = None;
    for row in rows {
        let id = row["id"].as_str()?;
        let selected = row["agent"].as_str().filter(|a| agent_id_shape_ok(a))?;
        if row["type"] != "agent-switched"
            || !id.starts_with("msg_")
            || id.len() <= 4
            || segment(id).is_err()
            || !ids.insert(id)
            || row["time"].as_object()?.len() != 1
            || row.as_object()?.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "type" | "id" | "time" | "agent" | "previous" | "metadata"
                )
            })
            || row.get("metadata").is_some_and(|v| !v.is_object())
            || row.get("previous") != last.map(serde_json::Value::String).as_ref()
        {
            return None;
        }
        stamp = row["time"]["created"]
            .as_i64()
            .filter(|t| *t >= stamp && *t <= updated)?;
        last = Some(selected.to_owned());
    }
    if last.as_deref() != Some(agent) {
        return None;
    }
    let project = root["projectID"]
        .as_str()
        .filter(|p| !p.trim().is_empty())?;
    let directory = root["location"]["directory"].as_str()?;
    Some(revision_digest(
        "oc-agent-selected-v1",
        &[
            sid,
            project,
            directory,
            &time["created"].to_string(),
            &updated.to_string(),
            &root["cost"].to_string(),
            &root["tokens"].to_string(),
            agent,
            &serde_json::to_string(rows).ok()?,
        ],
    ))
}

// 即便最新消息页已变化，也要读回会话，区分真实新忙回合与普通失证。
pub(in crate::services::opencode_native) struct Readback {
    pub after: Value,
    pub proof: Option<String>,
}

pub(super) async fn readback(
    client: &NativeClient,
    target: &NativeTarget,
    before: &Value,
    rows: &[Value],
    requested: Option<&str>,
) -> Option<Readback> {
    let peer = client.verified_peer()?;
    let root = before.get("data").unwrap_or(before);
    let location = root["location"]["directory"].as_str()?;
    let digest = history(root, &target.session_id, rows);
    let eligible = if digest.is_some() {
        client
            .read_json(
                "/api/agent",
                &[(SCOPE_QUERY_KEY.to_owned(), location.to_owned())],
            )
            .await
            .ok()
            .and_then(|list| primary_agents(&list, location).ok())
            .is_some_and(|options| {
                options.iter().any(|a| root["agent"] == a.id)
                    && requested.is_none_or(|agent| options.iter().any(|a| agent == a.id))
            })
    } else {
        false
    };
    let value = client
        .read_json(
            &format!("/api/session/{}", segment(&target.session_id).ok()?),
            &[],
        )
        .await
        .ok()?;
    if client.verified_peer() != Some(peer) || client.is_invalidated() {
        return None;
    }
    let after = value.get("data").unwrap_or(&value);
    let proof = digest.filter(|digest| {
        eligible
            && history(after, &target.session_id, rows).as_ref() == Some(digest)
            && Path::new(location).canonicalize().ok().as_ref() == Some(&target.directory)
    });
    Some(Readback {
        after: after.clone(),
        proof,
    })
}

pub(in crate::services::opencode_native) async fn recheck(
    snapshot: &DispatchSnapshot,
    state: &Value,
    requested: Option<&str>,
) -> Option<Readback> {
    let client = &snapshot.source_client;
    let mut valid = false;
    if let Ok((rows, true, false, _, true)) = read_records(client, &snapshot.target).await {
        valid = rows == snapshot.records;
    }
    let mut result = readback(
        client,
        &snapshot.target,
        state,
        if valid { &snapshot.records } else { &[] },
        requested,
    )
    .await?;
    if result.proof != snapshot.initial_mode {
        result.proof = None;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn r3_initial_mode_history() {
        let root = json!({"cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"id":"ses_x","projectID":"prj_x","location":{"directory":"/project"},"agent":"plan","time":{"created":10,"updated":15}});
        let row =
            json!({"id":"msg_x","type":"agent-switched","time":{"created":11},"agent":"plan"});
        let one = |v: &Value, r: &Value| history(v, "ses_x", std::slice::from_ref(r));
        let valid = one(&root, &row).unwrap();
        for path in [
            "/cost",
            "/tokens/input",
            "/tokens/output",
            "/tokens/reasoning",
            "/tokens/cache/read",
            "/tokens/cache/write",
        ] {
            for value in [json!(1), json!(-1), json!("0"), Value::Null, json!(false)] {
                let mut bad = root.clone();
                *bad.pointer_mut(path).unwrap() = value;
                assert!(one(&bad, &row).is_none(), "{path}");
            }
        }
        for path in ["/tokens", "/tokens/cache"] {
            let mut bad = root.clone();
            bad.pointer_mut(path).unwrap()["extra"] = json!(0);
            assert!(one(&bad, &row).is_none());
        }
        assert!(history(&root, "ses_other", std::slice::from_ref(&row)).is_none());
        assert!(history(&root, "ses_x", &[]).is_none());
        for (key, bad) in [
            ("agent", json!("build")),
            ("agent", Value::Null),
            ("outcome", json!("succeeded")),
            ("revert", json!({})),
            ("fork", json!({})),
            ("parentID", json!("ses_prev")),
            ("projectID", json!("")),
            ("error", json!({})),
        ] {
            let mut v = root.clone();
            v[key] = bad;
            assert!(one(&v, &row).is_none(), "{key}");
        }
        for key in ["busy", "idle", "archived", "created", "updated"] {
            let mut v = root.clone();
            v["time"][key] = json!(1);
            if key == "created" {
                v["time"][key] = json!(12);
            }
            assert!(one(&v, &row).is_none(), "{key}");
        }
        for ty in ["user", "assistant", "idle", "system", "unknown"] {
            let mut r = row.clone();
            r["type"] = json!(ty);
            assert!(one(&root, &r).is_none());
        }
        for (key, bad) in [
            ("id", json!("x")),
            ("id", json!("msg_/x")),
            ("time", json!({"created":9})),
            ("time", json!({"created":16})),
            ("agent", json!("build")),
            ("metadata", json!("bad")),
            ("previous", json!("build")),
            ("content", json!([])),
            ("sessionID", json!("ses_other")),
        ] {
            let mut r = row.clone();
            r[key] = bad;
            assert!(one(&root, &r).is_none(), "{key}");
        }
        let mut rows = vec![
            row.clone(),
            json!({"id":"msg_b","agent":"build","previous":"plan","time":{"created":12},"type":"agent-switched"}),
            json!({"id":"msg_p","agent":"plan","previous":"build","time":{"created":13},"type":"agent-switched"}),
        ];
        assert_ne!(valid, history(&root, "ses_x", &rows).unwrap());
        for (key, bad) in [
            ("id", json!("msg_x")),
            ("previous", json!("build")),
            ("time", json!({"created":10})),
        ] {
            let mut bad_rows = rows.clone();
            bad_rows[1][key] = bad;
            assert!(history(&root, "ses_x", &bad_rows).is_none());
        }
        rows[2].as_object_mut().unwrap().remove("previous");
        assert!(history(&root, "ses_x", &rows).is_none());
    }
}

// 原行只能从尚无回合证据进入保护态，且只能在主动认领的同一事务内退出。
pub(in crate::services::opencode_native) fn guard_draft(
    tx: &rusqlite::Connection,
    id: &str,
    protect: bool,
) -> rusqlite::Result<()> {
    let from = (!protect).then_some("manual_only");
    let to = protect.then_some("manual_only");
    let n=tx.execute("UPDATE opencode_outbox SET turn_terminal_evidence=?2 WHERE action_id=?1 AND dispatch_seq_v1 IS NULL
        AND previous_turn_id IS NULL AND started_turn_id IS NULL AND turn_terminal_evidence IS ?3",rusqlite::params![id,to,from])?;
    if n!=1 || !tx.query_row("SELECT EXISTS(SELECT 1 FROM opencode_outbox WHERE action_id=?1 AND dispatch_seq_v1 IS NULL
        AND previous_turn_id IS NULL AND started_turn_id IS NULL AND turn_terminal_evidence IS ?2)",rusqlite::params![id,to],|r|r.get::<_,bool>(0))? {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

#[test]
fn r3_initial_mode_protection_cas() {
    for protect in [true, false] {
        for fault in ["ignore", "rewrite", "none"] {
            let db = rusqlite::Connection::open_in_memory().unwrap();
            db.execute_batch("CREATE TABLE opencode_outbox(action_id TEXT PRIMARY KEY,turn_terminal_evidence TEXT,dispatch_seq_v1 INTEGER,previous_turn_id TEXT,started_turn_id TEXT);").unwrap();
            db.execute(
                "INSERT INTO opencode_outbox(action_id,turn_terminal_evidence) VALUES('a',?1)",
                [(!protect).then_some("manual_only")],
            )
            .unwrap();
            match fault {
                "ignore"=>db.execute_batch("CREATE TRIGGER lost BEFORE UPDATE ON opencode_outbox BEGIN SELECT RAISE(IGNORE); END;").unwrap(),
                "rewrite"=>db.execute_batch("CREATE TRIGGER changed AFTER UPDATE ON opencode_outbox BEGIN UPDATE opencode_outbox SET turn_terminal_evidence='active'; END;").unwrap(),
                _=>{}
            }
            let tx = db.unchecked_transaction().unwrap();
            assert_eq!(guard_draft(&tx, "a", protect).is_ok(), fault == "none");
            assert!(guard_draft(&tx, "missing", protect).is_err());
        }
    }
}
