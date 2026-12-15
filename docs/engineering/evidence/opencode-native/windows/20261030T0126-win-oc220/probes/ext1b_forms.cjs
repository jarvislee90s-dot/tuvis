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
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json, body: d.slice(0, 4000) }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const out = { runId: 'EXT1B-' + Date.now(), startedAt: new Date().toISOString(), cases: [] };
let sid = null;

async function newSession(t) {
  const r = await call('POST', '/api/session', { title: t, location: { directory: DIR } });
  sid = r.json && r.json.data && r.json.data.id;
  out.session = { status: r.status, id: sid };
}
async function mk(fields, title) {
  const c = await call('POST', `/api/session/${enc(sid)}/form`, { title: title || 'ext1b', fields });
  return { id: c.json && c.json.data && c.json.data.id, status: c.status, body: c.json };
}
async function st(id) { const r = await call('GET', `/api/session/${enc(sid)}/form/${enc(id)}`); return r.json && r.json.data ? r.json.data.state : { read: r.status }; }

async function tc(name, fields, steps, note) {
  const m = await mk(fields, name);
  const rec = { name, note, createStatus: m.status, formId: m.id };
  if (!m.id) { rec.createBody = m.body; out.cases.push(rec); return rec; }
  rec.steps = [];
  for (const ans of steps) {
    const rp = await call('POST', `/api/session/${enc(sid)}/form/${enc(m.id)}/reply`, { answer: ans });
    const s = await st(m.id);
    rec.steps.push({ answer: ans, status: rp.status, error: rp.json && rp.json._tag ? rp.json._tag + ':' + rp.json.message : null, state: s });
  }
  out.cases.push(rec);
  return rec;
}

const OPTS = [{ value: 'a', label: 'A' }, { value: 'b', label: 'B' }];

(async () => {
  await newSession('ext1b');

  // (a) proper partial-effect check: 4 required, 1 invalid
  await tc('effect-partial', [
    { key: 's', type: 'string', required: true },
    { key: 'n', type: 'number', minimum: 1, maximum: 10, required: true },
    { key: 'b', type: 'boolean', required: true },
    { key: 'm', type: 'multiselect', options: OPTS, minItems: 1, maxItems: 2, required: true },
  ], [{ s: 'ok', n: 5, b: true, m: ['a', 'b', 'c'] }, { s: 'ok', n: 5, b: true, m: ['a'] }], 'maxItems=2 违规一次 + 修正一次：是否存在部分生效');

  // (b) external acknowledge shapes
  await tc('external-ack-true', [{ key: 'q0', type: 'external', url: 'http://127.0.0.1:9/x' }], [{ q0: true }, { q0: 'true' }, { q0: { acknowledged: true } }, { acknowledged: true }, { q0: ['ack'] }], 'external 字段各种 ack 形状');
  const ackExtra = await call('POST', `/api/session/${enc(sid)}/form`, { title: 'ext-ack2', fields: [{ key: 'q0', type: 'external', url: 'http://127.0.0.1:9/x' }, { key: 'q1', type: 'string', required: true }] });
  if (ackExtra.json && ackExtra.json.data) {
    const fid = ackExtra.json.data.id;
    const shapes = [{ q1: 'x', q0: true }, { q1: 'x' }, { q1: 'x', q0: 'acknowledged' }];
    const tries = [];
    for (const sh of shapes) {
      const rp = await call('POST', `/api/session/${enc(sid)}/form/${enc(fid)}/reply`, { answer: sh });
      tries.push({ answer: sh, status: rp.status, error: rp.json ? rp.json._tag + ':' + rp.json.message : null, state: await st(fid) });
      if (rp.status === 204) break;
    }
    out.cases.push({ name: 'external-plus-required', note: 'external 与必答题同组：能否整组提交', formId: fid, steps: tries });
  }

  // (c) when referencing a LATER field
  await tc('when-forward-ref', [
    { key: 'q1', type: 'string', required: true, when: [{ key: 'q2', op: 'eq', value: 'y' }] },
    { key: 'q2', type: 'string', required: true },
  ], [{}], 'when 引用后面的字段');
  await tc('when-two-conditions-or', [
    { key: 'g1', type: 'string', required: true },
    { key: 'g2', type: 'string', required: true },
    { key: 'q9', type: 'string', required: true, when: [{ key: 'g1', op: 'eq', value: 'yes' }, { key: 'g2', op: 'eq', value: 'YES' }] },
  ], [{ g1: 'yes', g2: 'no', q9: 'x' }, ], 'when 两条件 case-sensitive 判定');

  // (d) multiselect with empty options
  await tc('multi-empty-options', [{ key: 'q0', type: 'multiselect', options: [], minItems: 1, required: true }], [{ q0: ['x'] }, { q0: [] }], 'options 为空数组且必选');
  await tc('string-empty-options-custom-false', [{ key: 'q0', type: 'string', options: [], custom: false, required: true }], [{ q0: 'x' }], 'options 空 + custom=false');
  await tc('string-custom-true-free', [{ key: 'q0', type: 'string', options: OPTS, custom: true, required: true }], [{ q0: 'zzz' }], 'custom=true 自由文本');

  // (e) Infinity/-Infinity as minimum/maximum at create
  const inf = await call('POST', `/api/session/${enc(sid)}/form`, { title: 'inf', fields: [{ key: 'q0', type: 'number', minimum: '-Infinity', maximum: 'Infinity', required: true }] });
  let infRec = { name: 'number-infinity-bounds', create: inf.status, createError: inf.json && inf.json._tag ? inf.json.message : null };
  if (inf.json && inf.json.data) {
    const fid = inf.json.data.id;
    const tries = [];
    for (const v of [-999999, 'Infinity', 1e308]) {
      const rp = await call('POST', `/api/session/${enc(sid)}/form/${enc(fid)}/reply`, { answer: { q0: v } });
      tries.push({ value: v, status: rp.status, error: rp.json ? rp.json._tag + ':' + rp.json.message : null, state: await st(fid) });
      if (rp.status === 204) break;
    }
    infRec.steps = tries;
  }
  out.cases.push(infRec);

  // (f) duplicate keys / order semantics
  await tc('duplicate-keys', [{ key: 'q0', type: 'string', required: true }, { key: 'q0', type: 'number', required: true }], [{ q0: 'x' }], '同 key 两个字段');

  // (g) does reply accept unknown top-level keys / wrong envelope
  const gForm = await mk([{ key: 'q0', type: 'string', required: true }], 'envelope');
  const bad = await call('POST', `/api/session/${enc(sid)}/form/${enc(gForm.id)}/reply`, { answers: { q0: 'x' } });
  out.cases.push({ name: 'envelope-wrong-key', note: '把 answer 写成 answers', formId: gForm.id, status: bad.status, body: bad.json });
  const extra = await call('POST', `/api/session/${enc(sid)}/form/${enc(gForm.id)}/reply`, { answer: { q0: 'x' }, extraField: 1 });
  out.cases.push({ name: 'envelope-extra-field', note: 'answer 外加未知字段', formId: gForm.id, status: extra.status, body: extra.json, state: await st(gForm.id) });

  // (h) form list shapes: session-scoped vs global with/without location
  const fl1 = await call('GET', `/api/session/${enc(sid)}/form`);
  const fl2 = await call('GET', '/api/form');
  const fl3 = await call('GET', `/api/form?${encodeURIComponent('location[directory]')}=${enc(DIR)}`);
  out.listChecks = {
    sessionScoped: { status: fl1.status, count: fl1.json && fl1.json.data ? fl1.json.data.length : null },
    globalNoLocation: { status: fl2.status, count: fl2.json && fl2.json.data ? fl2.json.data.length : null, sample: fl2.json && fl2.json.data ? fl2.json.data.slice(0, 2) : fl2.json },
    globalWithLocation: { status: fl3.status, count: fl3.json && fl3.json.data ? fl3.json.data.length : null },
  };

  // (i) GET form detail of an answered/cancelled form + DELETE semantics after settle
  const dForm = await mk([{ key: 'q0', type: 'string', required: true }], 'cancel-after-settle');
  await call('POST', `/api/session/${enc(sid)}/form/${enc(dForm.id)}/reply`, { answer: { q0: 'x' } });
  const del = await call('DELETE', `/api/session/${enc(sid)}/form/${enc(dForm.id)}`);
  out.cases.push({ name: 'delete-after-answered', formId: dForm.id, deleteStatus: del.status, deleteBody: del.json, stateAfterDelete: await st(dForm.id) });

  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('cases=' + out.cases.length + ' session=' + sid);
})();
