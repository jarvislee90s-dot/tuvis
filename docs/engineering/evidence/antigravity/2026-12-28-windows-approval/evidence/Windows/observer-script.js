// 只读观察器：读取 Antigravity CLI PreToolUse/PostToolUse 的 stdin，把脱敏白名单字段追加到测试日志。
// 不向 stdout 输出任何内容，不返回任何决定，不读取/记录文件正文、参数值、用户提示或路径原文。
'use strict';
const fs = require('node:fs');
const crypto = require('node:crypto');

// 提交副本仅把默认日志路径改为脚本同目录（原实测使用独立本地路径）；其余逻辑与实测脚本一致。
const LOG = process.env.AGY_OBSERVER_TEST_LOG || require('node:path').join(__dirname, 'observer-events.jsonl');
const h = (v) => crypto.createHash('sha256').update(String(v)).digest('hex').slice(0, 16);
const norm = (v) => String(v).replace(/^"|"$/g, '').replace(/\\/g, '/').toLowerCase();

function summary(raw) {
  const p = JSON.parse(raw);
  const tc = p.toolCall && typeof p.toolCall === 'object' ? p.toolCall : {};
  const args = tc.args && typeof tc.args === 'object' ? tc.args : {};
  const pathArg = args.Path ?? args.path;
  const record = {
    observed_at: new Date().toISOString(),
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
    error_present: Object.prototype.hasOwnProperty.call(p, 'error') ? typeof p.error === 'string' && p.error.length > 0 : null,
    stdin_bytes: raw.length,
  };
  return record;
}

let raw = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => { raw += chunk; });
process.stdin.on('end', () => {
  let rec;
  try {
    rec = summary(raw);
  } catch (e) {
    rec = { observed_at: new Date().toISOString(), parse_error: true, stdin_bytes: raw.length };
  }
  try {
    fs.appendFileSync(LOG, JSON.stringify(rec) + '\n', 'utf8');
  } catch (_) {
    // 观察器无 write 权限也不影响宿主原策略。
  }
  process.exit(0);
});
process.stdin.on('error', () => process.exit(0));
