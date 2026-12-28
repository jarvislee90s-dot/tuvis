// 只读观察器（本批 R2 副本，.cjs）：读取 Antigravity CLI PreToolUse/PostToolUse 的 stdin，
// 仅向本地 JSONL 追加脱敏白名单字段；stdout 恒为空、不返回任何决定、不记录正文/参数值/原始 ID/路径原文。
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');

const startedMs = Date.now();
const startedAt = new Date(startedMs).toISOString();
const LOG = process.env.AGY_OBSERVER_TEST_LOG || path.join(__dirname, '..', 'observer-events.jsonl');
const ERROR_FLAG = LOG + '.write-error';

const h = (v) => crypto.createHash('sha256').update(String(v)).digest('hex').slice(0, 16);
const norm = (v) => String(v).split('\\').join('/').toLowerCase();

function classifyError(err) {
  if (typeof err !== 'string' || err.length === 0) return { present: false, length: 0, categories: [] };
  const categories = [];
  if (/user denied permission/i.test(err)) categories.push('user_denied_permission');
  if (/permission check failed/i.test(err)) categories.push('permission_check_failed');
  if (/interrupt/i.test(err)) categories.push('interrupted');
  if (categories.length === 0) categories.push('other_error');
  return { present: true, length: err.length, categories };
}

function summary(raw) {
  const p = JSON.parse(raw);
  const tc = p.toolCall && typeof p.toolCall === 'object' ? p.toolCall : {};
  const args = tc.args && typeof tc.args === 'object' && !Array.isArray(tc.args) ? tc.args : {};
  const pathArg = args.Path ?? args.path;
  const errInfo = Object.prototype.hasOwnProperty.call(p, 'error')
    ? classifyError(p.error)
    : { present: null, length: null, categories: null };
  return {
    observer_version: 'r2-cjs-1',
    observed_at: startedAt,
    event: typeof p.hookEventName === 'string' ? p.hookEventName : null,
    payload_keys: Object.keys(p).sort(),
    tool: typeof tc.name === 'string' ? tc.name : null,
    tool_call_keys: Object.keys(tc).sort(),
    tool_id_present: typeof tc.id === 'string' && tc.id.length > 0,
    tool_id_hash: typeof tc.id === 'string' && tc.id.length > 0 ? h(tc.id) : null,
    args_keys: Object.keys(args).sort(),
    arg_path_present: typeof pathArg === 'string' && pathArg.length > 0,
    arg_path_hash: typeof pathArg === 'string' && pathArg.length > 0 ? h(norm(pathArg)) : null,
    step_idx: Number.isInteger(p.stepIdx) ? p.stepIdx : null,
    conversation_id_present: typeof p.conversationId === 'string' && p.conversationId.length > 0,
    conversation_id_hash: typeof p.conversationId === 'string' && p.conversationId.length > 0 ? h(p.conversationId) : null,
    root_conversation_id_present: typeof p.rootConversationId === 'string' && p.rootConversationId.length > 0,
    root_equals_conversation: typeof p.rootConversationId === 'string' && p.rootConversationId === p.conversationId,
    cwd_present: typeof p.cwd === 'string' && p.cwd.length > 0,
    workspace_paths_count: Array.isArray(p.workspacePaths) ? p.workspacePaths.length : null,
    transcript_path_present: typeof p.transcriptPath === 'string' && p.transcriptPath.length > 0,
    artifact_dir_present: typeof p.artifactDirectoryPath === 'string' && p.artifactDirectoryPath.length > 0,
    last_user_input_present: typeof p.lastUserInput === 'string' && p.lastUserInput.length > 0,
    model_name_present: typeof p.modelName === 'string' && p.modelName.length > 0,
    result_present: Object.prototype.hasOwnProperty.call(p, 'result') ? typeof p.result === 'string' && p.result.length > 0 : null,
    error_present: errInfo.present,
    error_length: errInfo.length,
    error_categories: errInfo.categories,
    stdin_bytes: rawBufferLength,
    stdin_chars: rawCharLength,
    hook_process_ms: Date.now() - startedMs,
    written_at: new Date().toISOString()
  };
}

let rawBufferLength = 0;
let rawCharLength = 0;
const chunks = [];
process.stdin.on('data', (chunk) => { chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)); });
process.stdin.on('end', () => {
  let rec;
  try {
    const buf = Buffer.concat(chunks);
    rawBufferLength = buf.length;
    const raw = buf.toString('utf8');
    rawCharLength = raw.length;
    rec = summary(raw);
  } catch (e) {
    rec = {
      observer_version: 'r2-cjs-1',
      observed_at: startedAt,
      parse_error: true,
      stdin_bytes: rawBufferLength,
      stdin_chars: rawCharLength,
      hook_process_ms: Date.now() - startedMs,
      written_at: new Date().toISOString()
    };
  }
  try {
    fs.appendFileSync(LOG, JSON.stringify(rec) + '\n', 'utf8');
  } catch (e) {
    // 不向 stdout/stderr 输出；尝试写独立的写入失败标记，便于区分“未触发”与“写日志失败”。
    try {
      fs.appendFileSync(ERROR_FLAG, JSON.stringify({ observed_at: startedAt, event: rec.event || null, err_code: e.code || 'error', err_name: e.name || 'Error' }) + '\n', 'utf8');
    } catch (_) {
      // 连标记也无法写入时保持静默退出 0，宿主策略不受影响。
    }
  }
  process.exit(0);
});
process.stdin.on('error', () => process.exit(0));
