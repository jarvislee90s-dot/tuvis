const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const host = new URL(reg.url).hostname;
const port = Number(new URL(reg.url).port);
const DIR = path.join(root, 'project');
fs.mkdirSync(DIR, { recursive: true });

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 20000 }, (res) => {
      let d = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { d += c; });
      res.on('end', () => {
        let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; }
        resolve({ status: res.statusCode, ms: Date.now() - started, body: d.split(reg.password).join('<REDACTED>'), json });
      });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const out = { runId: 'EXT-FORMS-' + Date.now(), startedAt: new Date().toISOString(), root, dir: DIR, cases: [], session: null };
let sid = null;

async function newSession() {
  const r = await call('POST', '/api/session', { title: 'ext-forms', location: { directory: DIR } });
  sid = r.json && r.json.data && r.json.data.id;
  out.session = { status: r.status, id: sid, body: r.json };
}

async function mk(title, fields) {
  const c = await call('POST', `/api/session/${enc(sid)}/form`, { title, fields });
  const id = c.json && c.json.data && c.json.data.id;
  return { id, createStatus: c.status, createBody: c.json };
}
async function reply(formId, answer) {
  return call('POST', `/api/session/${enc(sid)}/form/${enc(formId)}/reply`, { answer });
}
async function state(formId) {
  const r = await call('GET', `/api/session/${enc(sid)}/form/${enc(formId)}`);
  return r.json && r.json.data ? r.json.data.state : { readError: r.status };
}

async function tc(name, fields, answer, note) {
  const m = await mk(name, fields);
  if (!m.id) { out.cases.push({ name, note, createFailed: { status: m.createStatus, body: m.createBody } }); return; }
  let rp = null;
  if (answer !== undefined) rp = await reply(m.id, answer);
  const st = await state(m.id);
  out.cases.push({
    name,
    note,
    formId: m.id,
    createStatus: m.createStatus,
    answerSent: answer,
    replyStatus: rp ? rp.status : null,
    replyBody: rp ? rp.json : null,
    stateAfter: st,
  });
}

const OPTS = [{ value: 'a', label: 'A' }, { value: 'b', label: 'B' }, { value: 'c', label: 'C' }];

(async () => {
  await newSession();
  if (!sid) { out.fatal = 'session create failed'; fs.writeFileSync(outFile, JSON.stringify(out, null, 2)); return; }

  // --- string format / length / pattern
  await tc('str-email-invalid', [{ key: 'q0', type: 'string', format: 'email', required: true }], { q0: 'not-an-email' }, 'format=email 非法值');
  await tc('str-email-valid', [{ key: 'q0', type: 'string', format: 'email', required: true }], { q0: 'a@b.com' }, 'format=email 合法值');
  await tc('str-uri-invalid', [{ key: 'q0', type: 'string', format: 'uri', required: true }], { q0: 'no spaces allowed' }, 'format=uri 非法');
  await tc('str-date-invalid', [{ key: 'q0', type: 'string', format: 'date', required: true }], { q0: '2026-13-45' }, 'format=date 非法');
  await tc('str-datetime-invalid', [{ key: 'q0', type: 'string', format: 'date-time', required: true }], { q0: '2026-01-01' }, 'format=date-time 只给日期');
  await tc('str-minlength-short', [{ key: 'q0', type: 'string', minLength: 3, maxLength: 5, required: true }], { q0: 'ab' }, 'minLength 不足');
  await tc('str-maxlength-over', [{ key: 'q0', type: 'string', minLength: 3, maxLength: 5, required: true }], { q0: 'abcdef' }, 'maxLength 超出');
  await tc('str-length-ok', [{ key: 'q0', type: 'string', minLength: 3, maxLength: 5, required: true }], { q0: 'abcd' }, '长度合规');
  await tc('str-pattern-noMatch', [{ key: 'q0', type: 'string', pattern: '^A+$', required: true }], { q0: 'BBB' }, 'pattern 不匹配');
  await tc('str-pattern-match', [{ key: 'q0', type: 'string', pattern: '^A+$', required: true }], { q0: 'AAA' }, 'pattern 匹配');
  await tc('str-customFalse-freeText', [{ key: 'q0', type: 'string', options: OPTS, custom: false, required: true }], { q0: 'zzz' }, 'custom=false 提交选项外自由文本');
  await tc('str-options-labelNotValue', [{ key: 'q0', type: 'string', options: OPTS, custom: false, required: true }], { q0: 'A' }, '提交 label 而非 value');

  // --- number / integer
  await tc('num-string-value', [{ key: 'q0', type: 'number', minimum: 1, maximum: 10, required: true }], { q0: '5' }, 'number 字段给字符串');
  await tc('num-below-min', [{ key: 'q0', type: 'number', minimum: 1, maximum: 10, required: true }], { q0: 0.5 }, '低于 minimum');
  await tc('num-above-max', [{ key: 'q0', type: 'number', minimum: 1, maximum: 10, required: true }], { q0: 11 }, '高于 maximum');
  await tc('num-ok', [{ key: 'q0', type: 'number', minimum: 1, maximum: 10, required: true }], { q0: 5 }, '范围内');
  await tc('num-infinity', [{ key: 'q0', type: 'number', required: true }], { q0: 'Infinity' }, 'schema 允许 "Infinity" 字符串');
  await tc('int-fraction', [{ key: 'q0', type: 'integer', minimum: 1, maximum: 5, required: true }], { q0: 2.5 }, 'integer 给小数');
  await tc('int-ok', [{ key: 'q0', type: 'integer', minimum: 1, maximum: 5, required: true }], { q0: 3 }, 'integer 合规');

  // --- boolean
  await tc('bool-true', [{ key: 'q0', type: 'boolean', required: true }], { q0: true }, 'boolean 合规');
  await tc('bool-string', [{ key: 'q0', type: 'boolean', required: true }], { q0: 'true' }, 'boolean 给字符串');
  await tc('bool-missing-required', [{ key: 'q0', type: 'boolean', required: true }], {}, 'boolean required 缺答');

  // --- multiselect
  await tc('multi-empty-required', [{ key: 'q0', type: 'multiselect', options: OPTS, minItems: 1, required: true }], { q0: [] }, 'required + minItems=1 给空数组');
  await tc('multi-over-max', [{ key: 'q0', type: 'multiselect', options: OPTS, minItems: 1, maxItems: 2, required: true }], { q0: ['a', 'b', 'c'] }, '超出 maxItems');
  await tc('multi-unknown-value', [{ key: 'q0', type: 'multiselect', options: OPTS, minItems: 1, required: true }], { q0: ['a', 'zzz'] }, '选项外的值（custom 未设）');
  await tc('multi-string-not-array', [{ key: 'q0', type: 'multiselect', options: OPTS, minItems: 1, required: true }], { q0: 'a' }, '给字符串不是数组');
  await tc('multi-ok', [{ key: 'q0', type: 'multiselect', options: OPTS, minItems: 1, maxItems: 2, required: true }], { q0: ['a', 'b'] }, '合规');
  await tc('multi-custom-freeText', [{ key: 'q0', type: 'multiselect', options: OPTS, custom: true, minItems: 1, required: true }], { q0: ['a', 'free text'] }, 'custom=true 自由文本');
  await tc('multi-omit-optional', [{ key: 'q0', type: 'multiselect', options: OPTS }], {}, '可选 multiselect 省略');

  // --- default handling
  await tc('default-omitted', [{ key: 'q0', type: 'string', default: 'hello', required: false }], {}, '有 default 且省略，state.answer 是否补默认');
  await tc('default-boolean-required', [{ key: 'q0', type: 'boolean', default: false, required: true }], {}, 'default=false + required 省略');

  // --- external field
  await tc('external-create-only', [{ key: 'q0', type: 'external', url: 'http://127.0.0.1:9/x', title: 'Ext' }], undefined, 'external 字段能否创建（无 required/when 属性）');
  await tc('external-reply-empty', [{ key: 'q0', type: 'external', url: 'http://127.0.0.1:9/x' }], {}, 'external 空作答');
  await tc('external-reply-any', [{ key: 'q0', type: 'external', url: 'http://127.0.0.1:9/x' }], { q0: 'whatever' }, 'external 任意作答');
  await tc('external-bad-url', [{ key: 'q0', type: 'external', url: 'not a url' }], undefined, 'external 非法 url');

  // --- when semantics (AND vs OR, unknown key, cross-type)
  await tc('when-two-conditions-partial', [
    { key: 'gate', type: 'string', required: true },
    { key: 'gate2', type: 'string', required: true },
    { key: 'q9', type: 'string', required: true, when: [{ key: 'gate', op: 'eq', value: 'yes' }, { key: 'gate2', op: 'eq', value: 'yes' }] },
  ], { gate: 'yes', gate2: 'no' }, 'when 两条件：一条成立一条不成立（判定 AND/OR）');
  await tc('when-two-conditions-both', [
    { key: 'gate', type: 'string', required: true },
    { key: 'gate2', type: 'string', required: true },
    { key: 'q9', type: 'string', required: true, when: [{ key: 'gate', op: 'eq', value: 'yes' }, { key: 'gate2', op: 'eq', value: 'yes' }] },
  ], { gate: 'yes', gate2: 'yes', q9: 'x' }, 'when 两条件全成立');
  await tc('when-unknown-key', [
    { key: 'q9', type: 'string', required: true, when: [{ key: 'ghost', op: 'eq', value: 'yes' }] },
  ], {}, 'when 引用不存在的 key');
  await tc('when-neq-on-optional', [
    { key: 'gate', type: 'string' },
    { key: 'q9', type: 'string', required: true, when: [{ key: 'gate', op: 'neq', value: 'skip' }] },
  ], { q9: 'x' }, 'gate 省略时 neq 条件是否成立');
  await tc('when-numeric-value', [
    { key: 'gate', type: 'number', required: true },
    { key: 'q9', type: 'string', required: true, when: [{ key: 'gate', op: 'eq', value: 7 }] },
  ], { gate: 7, q9: 'x' }, 'when 数值比较');
  await tc('when-boolean-value', [
    { key: 'gate', type: 'boolean', required: true },
    { key: 'q9', type: 'string', required: true, when: [{ key: 'gate', op: 'eq', value: true }] },
  ], { gate: true, q9: 'x' }, 'when 布尔比较');
  await tc('when-on-hidden-required', [
    { key: 'gate', type: 'string', required: true },
    { key: 'q9', type: 'string', required: true, hidden: true, when: [{ key: 'gate', op: 'eq', value: 'no' }] },
  ], { gate: 'yes' }, 'hidden+required+when 不适用：省略是否可 204');
  await tc('self-referencing-when', [
    { key: 'q9', type: 'string', required: true, when: [{ key: 'q9', op: 'eq', value: 'x' }] },
  ], {}, 'when 引用自身');

  // --- mixed valid + invalid across types (partial-effect check)
  await tc('mixed-across-types', [
    { key: 's', type: 'string', required: true },
    { key: 'n', type: 'number', minimum: 1, maximum: 10, required: true },
    { key: 'b', type: 'boolean', required: true },
    { key: 'm', type: 'multiselect', options: OPTS, minItems: 1, required: true },
  ], { s: 'ok', n: 5, b: true, m: ['a', 'b', 'c'] }, '3 合法 + 1 非法（maxItems 未限）：观察是否部分生效');
  const mixedForm = out.cases[out.cases.length - 1];
  if (mixedForm.formId) {
    const again = await reply(mixedForm.formId, { s: 'ok', n: 5, b: true, m: ['a'] });
    const st = await state(mixedForm.formId);
    out.cases.push({ name: 'mixed-across-types-retry', note: '上一次非法后补合法整组重交', formId: mixedForm.formId, replyStatus: again.status, replyBody: again.json, stateAfter: st });
  }

  // --- large / odd shapes
  await tc('many-fields-30', Array.from({ length: 30 }, (_, i) => ({ key: 'q' + i, type: 'string', required: true })),
    Object.fromEntries(Array.from({ length: 30 }, (_, i) => ['q' + i, 'v' + i])), '30 个必答题一次提交');
  await tc('unicode-and-newline', [{ key: 'q0', type: 'string', required: true }], { q0: '中文\n第二行\r\n🎉' }, '含换行与 emoji 的答案');
  await tc('very-long-answer', [{ key: 'q0', type: 'string', required: true }], { q0: 'x'.repeat(20000) }, '2 万字符答案');
  await tc('zero-width-key', [{ key: '', type: 'string', required: true }], { '': 'v' }, '空 key');

  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('cases=' + out.cases.length + ' session=' + sid);
})();
