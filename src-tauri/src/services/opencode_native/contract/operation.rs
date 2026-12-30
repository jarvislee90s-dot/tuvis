//! OpenCode 原生契约：逐操作独立判定（无平台/版本分支）。

use std::collections::HashSet;

use serde_json::Value;

use super::super::types::{codes, Capabilities, NativeOperationId, OperationAvailability};
use super::{
    correlation_id_gaps, decision_words, delivery_words, form_detail_known, has_success_response,
    has_word, list_readable, only_delivery_words, operation, permission_request_known,
    read_agents_allowed, request_schema, resolve, saved_permissions_readable, schema_property,
    schema_ref_has_constraints, success_json_schema, verdict, AGENT_PATH, FORM_LIST_PATH,
    FORM_REPLY_PATH, INBOX_ITEM_PATH, INBOX_PATH, INTERRUPT_PATH, MESSAGE_PATH,
    PERMISSION_LIST_PATH, PERMISSION_REPLY_PATH, PERMISSION_SAVED_PATH, PROMPT_PATH,
};

const MAX_SCHEMA_DEPTH: usize = 16;
const MAX_SCHEMA_NODES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OperationContract {
    pub operations: Capabilities,
    pub attachments: bool,
    pub steer: bool,
    pub forms_readable: bool,
    pub permissions_readable: bool,
}

/// 解析本地 `#/...` `$ref`，带深度上限、节点预算、循环检测与 `$ref` 同级约束拒绝。
fn resolve_bounded<'a>(
    doc: &'a Value,
    mut schema: &'a Value,
    depth: usize,
    budget: &mut usize,
    visited: &mut Vec<&'a str>,
) -> Option<&'a Value> {
    let mut cur_depth = depth;
    loop {
        if cur_depth >= MAX_SCHEMA_DEPTH || *budget == 0 {
            return None;
        }
        *budget -= 1;
        if schema.get("$ref").is_none() {
            return Some(schema);
        }
        if schema_ref_has_constraints(schema) {
            return None;
        }
        let reference = schema.get("$ref")?.as_str()?;
        let pointer = reference.strip_prefix('#').filter(|p| p.starts_with('/'))?;
        if visited.contains(&reference) {
            return None;
        }
        visited.push(reference);
        schema = doc.pointer(pointer)?;
        cur_depth += 1;
    }
}

pub(super) fn resolve_schema<'a>(doc: &'a Value, schema: &'a Value) -> Option<&'a Value> {
    let mut budget = MAX_SCHEMA_NODES;
    let mut visited = Vec::new();
    resolve_bounded(doc, schema, 0, &mut budget, &mut visited)
}

pub(super) fn raw_schema_property<'a>(
    doc: &'a Value,
    schema: &'a Value,
    name: &str,
) -> Option<&'a Value> {
    resolve_schema(doc, schema)?.get("properties")?.get(name)
}

fn is_combinator_free_annotation(schema: &Value, allowed_key: &str) -> bool {
    schema.as_object().is_some_and(|obj| {
        obj.keys().all(|key| {
            key == allowed_key
                || matches!(
                    key.as_str(),
                    "description" | "title" | "default" | "examples"
                )
        })
    })
}

fn is_null_schema<'a>(
    doc: &'a Value,
    schema: &'a Value,
    depth: usize,
    budget: &mut usize,
    visited: &mut Vec<&'a str>,
) -> bool {
    let saved = visited.len();
    let Some(resolved) = resolve_bounded(doc, schema, depth, budget, visited) else {
        visited.truncate(saved);
        return false;
    };
    let ok = resolved.as_object().is_some_and(|obj| {
        obj.keys().all(|key| {
            matches!(
                key.as_str(),
                "type" | "enum" | "const" | "description" | "title" | "default" | "examples"
            )
        })
    }) && (resolved.get("type").and_then(Value::as_str) == Some("null")
        || resolved.get("const") == Some(&Value::Null)
        || resolved
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.len() == 1 && values[0].is_null()));
    visited.truncate(saved);
    ok
}

fn supports_delivery_bounded<'a>(
    doc: &'a Value,
    schema: &'a Value,
    word: &str,
    depth: usize,
    budget: &mut usize,
    visited: &mut Vec<&'a str>,
) -> Option<bool> {
    if depth >= MAX_SCHEMA_DEPTH || *budget == 0 {
        return None;
    }
    let saved = visited.len();
    let resolved = resolve_bounded(doc, schema, depth, budget, visited)?;
    let result = supports_delivery_resolved(doc, resolved, word, depth + 1, budget, visited);
    visited.truncate(saved);
    result
}

fn supports_delivery_resolved<'a>(
    doc: &'a Value,
    resolved: &'a Value,
    word: &str,
    depth: usize,
    budget: &mut usize,
    visited: &mut Vec<&'a str>,
) -> Option<bool> {
    // 未证实组合子/否定约束一律 fail-closed。
    if ["allOf", "not", "if", "then", "else"]
        .iter()
        .any(|key| resolved.get(*key).is_some())
    {
        return None;
    }
    if let Some(any_of) = resolved.get("anyOf") {
        if !is_combinator_free_annotation(resolved, "anyOf") {
            return None;
        }
        let variants = any_of.as_array()?;
        if variants.is_empty() {
            return None;
        }
        let mut matched = false;
        for variant in variants {
            if is_null_schema(doc, variant, depth, budget, visited) {
                continue;
            }
            let branch = supports_delivery_bounded(doc, variant, word, depth, budget, visited)?;
            if branch {
                matched = true;
            }
        }
        return Some(matched);
    }
    if let Some(one_of) = resolved.get("oneOf") {
        if !is_combinator_free_annotation(resolved, "oneOf") {
            return None;
        }
        let variants = one_of.as_array()?;
        if variants.is_empty() {
            return None;
        }
        let mut match_count = 0usize;
        for variant in variants {
            if is_null_schema(doc, variant, depth, budget, visited) {
                continue;
            }
            if supports_delivery_bounded(doc, variant, word, depth, budget, visited)? {
                match_count += 1;
            }
        }
        // oneOf 必须唯一匹配：0 或 >=2（歧义）都拒。
        return Some(match_count == 1);
    }
    // 叶子节点：必须是接受 string 的 schema（含 `type: ["string", "null"]`）。
    if !accepts_type(resolved, "string") {
        return Some(false);
    }
    if let Some(constant) = resolved.get("const") {
        return Some(constant.as_str() == Some(word));
    }
    let Some(words) = resolved.get("enum").and_then(Value::as_array) else {
        return Some(false);
    };
    Some(has_word(words, word))
}

pub(super) fn supports_delivery(doc: &Value, schema: &Value, word: &str) -> bool {
    let mut budget = MAX_SCHEMA_NODES;
    let mut visited = Vec::new();
    supports_delivery_bounded(doc, schema, word, 0, &mut budget, &mut visited) == Some(true)
}

fn accepts_type(schema: &Value, expected: &str) -> bool {
    match schema.get("type") {
        Some(Value::String(kind)) => kind == expected,
        Some(Value::Array(kinds)) => has_word(kinds, expected),
        _ => false,
    }
}

fn supports_attachments(doc: &Value, schema: &Value) -> bool {
    let Some(files) = schema_property(doc, schema, "files") else {
        return false;
    };
    if files.get("type").and_then(Value::as_str) != Some("array") {
        return false;
    }
    let Some(items) = files.get("items").and_then(|items| resolve(doc, items)) else {
        return false;
    };
    if items.get("type").and_then(Value::as_str) != Some("object") {
        return false;
    }
    ["uri", "name"].iter().all(|name| {
        schema_property(doc, items, name)
            .is_some_and(|field| field.get("type").and_then(Value::as_str) == Some("string"))
    })
}

/// 检查路径项与操作参数：不允许未知 `$ref`、重复 `(name, in)` 或客户端无法提供的必填参数。
fn params_compatible(
    doc: &Value,
    path: &str,
    method: &str,
    allowed_required: &[(&str, &str)],
) -> bool {
    let Some(path_item) = doc.get("paths").and_then(|paths| paths.get(path)) else {
        return false;
    };
    if path_item.get("$ref").is_some()
        || path_item
            .get("parameters")
            .is_some_and(|params| !params.as_array().is_some_and(Vec::is_empty))
    {
        return false;
    }
    let Some(op) = operation(doc, path, method) else {
        return false;
    };
    let Some(raw_params) = op.get("parameters") else {
        return true;
    };
    let Some(params) = raw_params.as_array() else {
        return false;
    };
    let mut keys = HashSet::new();
    params.iter().all(|parameter| {
        resolve(doc, parameter).is_some_and(|parameter| {
            let name = parameter.get("name").and_then(Value::as_str);
            let location = parameter.get("in").and_then(Value::as_str);
            let required_valid = parameter.get("required").is_none_or(Value::is_boolean);
            let is_required = parameter.get("required").and_then(Value::as_bool) == Some(true);
            name.zip(location).is_some_and(|key| {
                keys.insert(key)
                    && required_valid
                    && parameter.get("content").is_none()
                    && (!is_required || allowed_required.contains(&key))
            })
        })
    })
}

/// 必填字段必须全部属于客户端可提供的字段集合。
fn required_fields_supported(schema: &Value, allowed: &[&str]) -> bool {
    match schema.get("required") {
        None => true,
        Some(Value::Array(fields)) => fields
            .iter()
            .all(|field| field.as_str().is_some_and(|name| allowed.contains(&name))),
        Some(_) => false,
    }
}

/// 递归检查响应体 `delivery` 字段的所有非 null 分支是否只含 `DeliveryKind` 已知词。
fn response_delivery_words_safe<'a>(
    doc: &'a Value,
    schema: &'a Value,
    depth: usize,
    budget: &mut usize,
    visited: &mut Vec<&'a str>,
) -> bool {
    if depth >= MAX_SCHEMA_DEPTH || *budget == 0 {
        return false;
    }
    let saved = visited.len();
    let Some(resolved) = resolve_bounded(doc, schema, depth, budget, visited) else {
        visited.truncate(saved);
        return false;
    };
    let ok = response_delivery_words_safe_resolved(doc, resolved, depth + 1, budget, visited);
    visited.truncate(saved);
    ok
}

fn response_delivery_words_safe_resolved<'a>(
    doc: &'a Value,
    resolved: &'a Value,
    depth: usize,
    budget: &mut usize,
    visited: &mut Vec<&'a str>,
) -> bool {
    if ["allOf", "not", "if", "then", "else"]
        .iter()
        .any(|key| resolved.get(*key).is_some())
    {
        return false;
    }
    if is_null_schema(doc, resolved, depth, budget, visited) {
        return true;
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(union) = resolved.get(key) {
            if !is_combinator_free_annotation(resolved, key) {
                return false;
            }
            let Some(variants) = union.as_array() else {
                return false;
            };
            if variants.is_empty() {
                return false;
            }
            return variants.iter().all(|variant| {
                is_null_schema(doc, variant, depth, budget, visited)
                    || response_delivery_words_safe(doc, variant, depth, budget, visited)
            });
        }
    }
    if let Some(constant) = resolved.get("const") {
        return constant.is_null() || matches!(constant.as_str(), Some("queue") | Some("steer"));
    }
    match resolved.get("enum") {
        None => true,
        Some(Value::Array(words)) => words
            .iter()
            .all(|word| word.is_null() || matches!(word.as_str(), Some("queue") | Some("steer"))),
        Some(_) => false,
    }
}

/// 检查 2xx 响应体中 `delivery` 字段（顶层或 `data` 信封内）的枚举是否只含 `DeliveryKind` 已知词。
pub(super) fn response_delivery_safe(doc: &Value, op: &Value) -> bool {
    let Some(schema) = success_json_schema(op).and_then(|s| resolve_schema(doc, s)) else {
        return false;
    };
    let delivery = raw_schema_property(doc, schema, "delivery").or_else(|| {
        raw_schema_property(doc, schema, "data")
            .and_then(|data| raw_schema_property(doc, data, "delivery"))
    });
    match delivery {
        None => true,
        Some(field) => {
            let mut budget = MAX_SCHEMA_NODES;
            let mut visited = Vec::new();
            response_delivery_words_safe(doc, field, 0, &mut budget, &mut visited)
        }
    }
}

/// 逐操作独立契约判定（纯函数，无平台/版本分支）。
pub(crate) fn evaluate_operation_contract(doc: &Value) -> OperationContract {
    let messages_ok = params_compatible(doc, MESSAGE_PATH, "get", &[("sessionID", "path")])
        && list_readable(doc, MESSAGE_PATH);

    let prompt_op = operation(doc, PROMPT_PATH, "post");
    let prompt_req = prompt_op
        .and_then(request_schema)
        .and_then(|schema| resolve_schema(doc, schema));
    let prompt_params_ok = params_compatible(doc, PROMPT_PATH, "post", &[("sessionID", "path")]);
    let prompt_response_ok = prompt_op.is_some_and(|op| {
        success_json_schema(op)
            .and_then(|schema| resolve_schema(doc, schema))
            .is_some()
            && response_delivery_safe(doc, op)
    });

    let prompt_delivery =
        prompt_req.and_then(|schema| raw_schema_property(doc, schema, "delivery"));
    let prompt_supports_queue =
        prompt_delivery.is_some_and(|schema| supports_delivery(doc, schema, "queue"));
    let prompt_supports_steer =
        prompt_delivery.is_some_and(|schema| supports_delivery(doc, schema, "steer"));
    let attachments = prompt_req.is_some_and(|schema| supports_attachments(doc, schema));

    let prompt_body_ok = prompt_req.is_some_and(|schema| {
        schema
            .get("type")
            .is_none_or(|_| accepts_type(schema, "object"))
            && required_fields_supported(schema, &["text", "id", "delivery"])
            && schema_property(doc, schema, "text").is_some_and(|text| accepts_type(text, "string"))
    });
    let prompt_shape_ok = prompt_params_ok && prompt_body_ok && prompt_response_ok;
    let id_gaps = correlation_id_gaps(doc);
    let send_ok = prompt_shape_ok && prompt_supports_queue && id_gaps.is_empty() && messages_ok;

    // inbox 读：要求路径参数兼容、`data` 为数组、且消费的 delivery 枚举穷尽于 {queue, steer}。
    let inbox_delivery_words = delivery_words(doc);
    let inbox_delivery_known = inbox_delivery_words.is_some_and(|words| only_delivery_words(words));
    let inbox_delivery_has_steer =
        inbox_delivery_words.is_some_and(|words| has_word(words, "steer"));
    let inbox_ok = params_compatible(doc, INBOX_PATH, "get", &[("sessionID", "path")])
        && list_readable(doc, INBOX_PATH)
        && inbox_delivery_known;

    let steer = prompt_supports_steer && inbox_delivery_has_steer;

    // DELETE 对未知/已投递 id 都返回 204，204 本身不是撤回证据 ⇒ 必须能回读 inbox。
    let retract_ok = inbox_ok
        && params_compatible(
            doc,
            INBOX_ITEM_PATH,
            "delete",
            &[("sessionID", "path"), ("inboxID", "path")],
        )
        && operation(doc, INBOX_ITEM_PATH, "delete").is_some_and(has_success_response);

    // 原生插队 = PATCH 既有 inbox 项的 delivery 为 steer，且 inbox 回读可证 steer。
    let promote_ok = inbox_ok
        && inbox_delivery_has_steer
        && params_compatible(
            doc,
            INBOX_ITEM_PATH,
            "patch",
            &[("sessionID", "path"), ("inboxID", "path")],
        )
        && operation(doc, INBOX_ITEM_PATH, "patch").is_some_and(|op| {
            has_success_response(op)
                && request_schema(op)
                    .and_then(|schema| resolve(doc, schema))
                    .is_some_and(|schema| {
                        schema
                            .get("type")
                            .is_none_or(|_| accepts_type(schema, "object"))
                            && required_fields_supported(schema, &["delivery"])
                            && raw_schema_property(doc, schema, "delivery")
                                .is_some_and(|delivery| supports_delivery(doc, delivery, "steer"))
                    })
        });

    let forms_readable = params_compatible(doc, FORM_LIST_PATH, "get", &[("sessionID", "path")])
        && list_readable(doc, FORM_LIST_PATH)
        && form_detail_known(doc);
    let permissions_readable =
        params_compatible(doc, PERMISSION_LIST_PATH, "get", &[("sessionID", "path")])
            && list_readable(doc, PERMISSION_LIST_PATH)
            && permission_request_known(doc);
    let pending_ok = forms_readable && permissions_readable;

    // 整组答题：需要 form 可读、参数兼容、reply 请求体可由 `answer` 满足且有 2xx 响应。
    let answer_ok = forms_readable
        && params_compatible(
            doc,
            FORM_REPLY_PATH,
            "post",
            &[("sessionID", "path"), ("formID", "path")],
        )
        && operation(doc, FORM_REPLY_PATH, "post").is_some_and(|op| {
            has_success_response(op)
                && request_schema(op)
                    .and_then(|schema| resolve(doc, schema))
                    .is_some_and(|schema| {
                        required_fields_supported(schema, &["answer"])
                            && schema
                                .get("required")
                                .and_then(Value::as_array)
                                .is_some_and(|required| has_word(required, "answer"))
                            && schema_property(doc, schema, "answer").is_some()
                    })
        });

    let reply_post = operation(doc, PERMISSION_REPLY_PATH, "post").filter(|op| {
        params_compatible(
            doc,
            PERMISSION_REPLY_PATH,
            "post",
            &[("sessionID", "path"), ("requestID", "path")],
        ) && has_success_response(op)
            && request_schema(op)
                .and_then(|schema| resolve(doc, schema))
                .is_some_and(|schema| {
                    required_fields_supported(schema, &["decision"])
                        && schema_property(doc, schema, "decision").is_some()
                })
    });
    let decisions = decision_words(doc);
    let once_ok = permissions_readable
        && reply_post.is_some()
        && decisions.is_some_and(|words| has_word(words, "once"));
    let reject_ok = permissions_readable
        && reply_post.is_some()
        && decisions.is_some_and(|words| has_word(words, "reject"));
    let saved_ok = params_compatible(doc, PERMISSION_SAVED_PATH, "get", &[("projectID", "query")])
        && saved_permissions_readable(doc);
    let always_ok = permissions_readable
        && reply_post.is_some()
        && decisions.is_some_and(|words| has_word(words, "always"))
        && saved_ok;

    let stop_ok = params_compatible(doc, INTERRUPT_PATH, "post", &[("sessionID", "path")])
        && operation(doc, INTERRUPT_PATH, "post").is_some_and(|op| {
            op.get("requestBody")
                .and_then(|rb| rb.get("required"))
                .and_then(Value::as_bool)
                != Some(true)
                && success_json_schema(op)
                    .and_then(|schema| resolve(doc, schema))
                    .and_then(|schema| schema_property(doc, schema, "interrupted"))
                    .is_some_and(|field| {
                        field.get("type").and_then(Value::as_str) == Some("boolean")
                    })
        });

    let set_agent_ok = read_agents_allowed(doc)
        && params_compatible(doc, AGENT_PATH, "post", &[("sessionID", "path")])
        && operation(doc, AGENT_PATH, "post").is_some_and(|op| {
            has_success_response(op)
                && request_schema(op)
                    .and_then(|schema| resolve(doc, schema))
                    .is_some_and(|schema| {
                        required_fields_supported(schema, &["agent"])
                            && schema_property(doc, schema, "agent")
                                .is_some_and(|agent| accepts_type(agent, "string"))
                    })
        });

    let mut caps = Capabilities::new();
    caps.insert(
        NativeOperationId::ReadAgents,
        verdict(
            read_agents_allowed(doc),
            "GET session object and GET /api/agent list",
            "missing session object or agent list read contract",
        ),
    );
    caps.insert(
        NativeOperationId::ReadMessages,
        verdict(
            messages_ok,
            "GET /api/session/{sessionID}/message (data[])",
            "missing GET /api/session/{sessionID}/message with data[]",
        ),
    );
    caps.insert(
        NativeOperationId::Send,
        if send_ok {
            verdict(
                true,
                "POST /api/session/{sessionID}/prompt (queue, id in + echo) + message readback",
                "",
            )
        } else if prompt_shape_ok && prompt_supports_queue && !id_gaps.is_empty() {
            OperationAvailability {
                allowed: false,
                evidence: format!(
                    "prompt contract lacks client id support: {}",
                    id_gaps.join(", ")
                ),
                reason_code: Some(codes::OC_CONTRACT_ID_UNSUPPORTED.to_string()),
            }
        } else {
            let mut reasons = Vec::new();
            if !prompt_params_ok {
                reasons.push("params".to_string());
            }
            if !prompt_body_ok {
                reasons.push("body".to_string());
            }
            if !prompt_supports_queue {
                reasons.push("delivery".to_string());
            }
            if !prompt_response_ok {
                reasons.push("response".to_string());
            }
            if !id_gaps.is_empty() {
                reasons.push(format!("id_echo({})", id_gaps.join(", ")));
            }
            if !messages_ok {
                reasons.push("message_readback".to_string());
            }
            OperationAvailability {
                allowed: false,
                evidence: format!(
                    "missing POST /api/session/{{sessionID}}/prompt (queue) or its message readback: {}",
                    reasons.join(", ")
                ),
                reason_code: Some(codes::OC_CONTRACT_MISSING.to_string()),
            }
        },
    );
    caps.insert(
        NativeOperationId::ReadInbox,
        verdict(
            inbox_ok,
            "GET /api/session/{sessionID}/inbox + known delivery words",
            "missing GET /api/session/{sessionID}/inbox or known delivery words",
        ),
    );
    caps.insert(
        NativeOperationId::Retract,
        verdict(
            retract_ok,
            "DELETE /api/session/{sessionID}/inbox/{inboxID} + inbox readback",
            "missing DELETE /api/session/{sessionID}/inbox/{inboxID} or inbox readback",
        ),
    );
    caps.insert(
        NativeOperationId::PromoteInbox,
        verdict(
            promote_ok,
            "PATCH /api/session/{sessionID}/inbox/{inboxID} (delivery=steer) + inbox readback",
            "missing PATCH /api/session/{sessionID}/inbox/{inboxID} (steer) or inbox readback",
        ),
    );
    caps.insert(
        NativeOperationId::ReadPending,
        verdict(
            pending_ok,
            "GET .../form + GET .../permission (session scoped)",
            "missing session-scoped form/permission read",
        ),
    );
    caps.insert(
        NativeOperationId::PermissionOnce,
        verdict(
            once_ok,
            "POST .../permission/{requestID}/reply decision=once",
            "missing once decision or permission read",
        ),
    );
    caps.insert(
        NativeOperationId::PermissionReject,
        verdict(
            reject_ok,
            "POST .../permission/{requestID}/reply decision=reject",
            "missing reject decision or permission read",
        ),
    );
    caps.insert(
        NativeOperationId::AnswerGroup,
        verdict(
            answer_ok,
            "POST .../form/{formID}/reply (Form.Reply.answer) + form read",
            "missing Form.Reply.answer shape or form read",
        ),
    );
    caps.insert(
        NativeOperationId::StopSession,
        verdict(
            stop_ok,
            "POST .../interrupt returns {interrupted: boolean}",
            "missing session interrupt response",
        ),
    );
    caps.insert(
        NativeOperationId::SetAgent,
        verdict(
            set_agent_ok,
            "POST .../agent accepts {agent}",
            "missing session agent switch shape",
        ),
    );
    caps.insert(
        NativeOperationId::PermissionAlways,
        verdict(
            always_ok,
            "POST .../permission/{requestID}/reply decision=always + GET /api/permission/saved readback",
            "missing always decision, permission reply, or saved-permission readback",
        ),
    );

    OperationContract {
        operations: caps,
        attachments,
        steer,
        forms_readable,
        permissions_readable,
    }
}
