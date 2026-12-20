//! OpenCode 原生契约：逐操作独立判定（无平台/版本分支）。

use std::collections::HashSet;

use serde_json::Value;

use super::super::types::{codes, Capabilities, NativeOperationId, OperationAvailability};
use super::{
    correlation_id_gaps, decision_words, delivery_words, form_detail_known, has_success_response,
    has_word, list_readable, only_delivery_words, operation, permission_request_known,
    read_agents_allowed, request_schema, resolve, saved_permissions_readable, schema_property,
    success_json_schema, verdict, AGENT_PATH, FORM_LIST_PATH, FORM_REPLY_PATH, INBOX_ITEM_PATH,
    INBOX_PATH, INTERRUPT_PATH, MESSAGE_PATH, PERMISSION_LIST_PATH, PERMISSION_REPLY_PATH,
    PERMISSION_SAVED_PATH, PROMPT_PATH,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OperationContract {
    pub operations: Capabilities,
    pub attachments: bool,
    pub steer: bool,
    pub forms_readable: bool,
    pub permissions_readable: bool,
}

fn supports_delivery(schema: &Value, word: &str) -> bool {
    schema.get("type").and_then(|v| v.as_str()) == Some("string")
        && schema
            .get("enum")
            .and_then(|v| v.as_array())
            .is_some_and(|words| words.iter().any(|v| v.as_str() == Some(word)))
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

/// 检查 2xx 响应体中 `delivery` 字段（顶层或 `data` 信封内）的枚举是否只含 `DeliveryKind` 已知词。
fn response_delivery_safe(doc: &Value, op: &Value) -> bool {
    let Some(schema) = success_json_schema(op).and_then(|s| resolve(doc, s)) else {
        return false;
    };
    let delivery = schema_property(doc, schema, "delivery").or_else(|| {
        schema_property(doc, schema, "data").and_then(|data| schema_property(doc, data, "delivery"))
    });
    match delivery
        .and_then(|d| d.get("enum"))
        .and_then(Value::as_array)
    {
        None => true,
        Some(words) => only_delivery_words(words),
    }
}

/// 逐操作独立契约判定（纯函数，无平台/版本分支）。
pub(crate) fn evaluate_operation_contract(doc: &Value) -> OperationContract {
    let messages_ok = params_compatible(doc, MESSAGE_PATH, "get", &[("sessionID", "path")])
        && list_readable(doc, MESSAGE_PATH);

    let prompt_op = operation(doc, PROMPT_PATH, "post");
    let prompt_req = prompt_op
        .and_then(request_schema)
        .and_then(|schema| resolve(doc, schema));
    let prompt_params_ok = params_compatible(doc, PROMPT_PATH, "post", &[("sessionID", "path")]);
    let prompt_response_ok = prompt_op.is_some_and(|op| {
        success_json_schema(op)
            .and_then(|schema| resolve(doc, schema))
            .is_some()
            && response_delivery_safe(doc, op)
    });

    let prompt_delivery = prompt_req.and_then(|schema| schema_property(doc, schema, "delivery"));
    let prompt_supports_queue =
        prompt_delivery.is_some_and(|schema| supports_delivery(schema, "queue"));
    let prompt_supports_steer =
        prompt_delivery.is_some_and(|schema| supports_delivery(schema, "steer"));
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
                            && schema_property(doc, schema, "delivery")
                                .is_some_and(|delivery| supports_delivery(delivery, "steer"))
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

    let set_agent_ok = params_compatible(doc, AGENT_PATH, "post", &[("sessionID", "path")])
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
            verdict(
                false,
                "",
                "missing POST /api/session/{sessionID}/prompt (queue) or its message readback",
            )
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
