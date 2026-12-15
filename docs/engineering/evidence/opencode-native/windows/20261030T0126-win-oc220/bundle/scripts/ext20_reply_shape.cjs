// Pin the native reply/message shape for attachments: which key path holds text and files,
// for (a) the POST prompt response, (b) the list read, (c) the single-message read.
const fs = require('fs'), path = require('path'), http = require('http');
const root = process.argv[2], outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const DIR = path.join(root, 'project');
fs.mkdirSync(DIR, { recursive: true });
function call(method, p, bodyArg) {
  return new Promise((res) => {
    const raw = bodyArg === undefined ? undefined : JSON.stringify(bodyArg);
    const h = { authorization: auth, accept: 'application/json' };
    if (raw !== undefined) { h['content-type'] = 'application/json'; h['content-length'] = Buffer.byteLength(raw); }
    const r = http.request({ host: u.hostname, port: Number(u.port), path: p, method, headers: h, timeout: 60000 }, (x) => {
      let d = ''; x.setEncoding('utf8'); x.on('data', (c) => { d += c; });
      x.on('end', () => { let j; try { j = JSON.parse(d); } catch { j = undefined; } res({ status: x.statusCode, json: j, bytes: Buffer.byteLength(d) }); });
    });
    r.on('error', (e) => res({ error: String(e) }));
    if (raw !== undefined) r.write(raw); r.end();
  });
}
const enc = encodeURIComponent;
// summarise a message record: key paths + lengths only, never content
function shape(m) {
  if (!m) return null;
  const b64 = (arr) => Array.isArray(arr) ? arr.map((f) => ({ keys: Object.keys(f), mime: f.mime, dataLen: (f.data || '').length, sourceType: f.source ? f.source.type : null, uriLen: f.source && f.source.uri ? f.source.uri.length : 0 })) : undefined;
  return {
    topKeys: Object.keys(m),
    type: m.type,
    hasTopText: m.text !== undefined, topTextLen: typeof m.text === 'string' ? m.text.length : null,
    hasTopFiles: m.files !== undefined, topFiles: b64(m.files),
    hasPayload: m.payload !== undefined,
    payloadKeys: m.payload ? Object.keys(m.payload) : null,
    payloadTextLen: m.payload && typeof m.payload.text === 'string' ? m.payload.text.length : null,
    payloadFiles: m.payload ? b64(m.payload.files) : undefined,
    agents: m.agents !== undefined ? m.agents : (m.payload && m.payload.agents),
  };
}
(async () => {
  const out = { runId: 'R6-SHAPE-' + Date.now(), version: reg.version, cases: [] };
  const s = (await call('POST', '/api/session', { title: 'r6-shape', location: { directory: DIR } })).json.data;
  out.session = s.id;
  const p1 = path.join(DIR, 'shape-1.txt'); fs.writeFileSync(p1, 'A'.repeat(1024 * 1024));
  const p2 = path.join(DIR, 'shape-2.txt'); fs.writeFileSync(p2, 'B'.repeat(2048));
  const uri = (x) => 'file:///' + x.split('\\').join('/');

  const promptRes = await call('POST', `/api/session/${enc(s.id)}/prompt`, { text: 'SHAPE-TWO-FILES', files: [{ uri: uri(p1) }, { uri: uri(p2) }], delivery: 'steer' });
  out.cases.push({ where: 'POST prompt response', status: promptRes.status, envelopeKeys: Object.keys(promptRes.json || {}), shape: shape(promptRes.json && promptRes.json.data), responseBytes: promptRes.bytes });

  await new Promise((r) => setTimeout(r, 1200));
  const list = await call('GET', `/api/session/${enc(s.id)}/message?limit=10&order=asc`);
  const arr = (list.json && list.json.data) || [];
  out.cases.push({
    where: 'GET message list', status: list.status, responseBytes: list.bytes, count: arr.length,
    types: arr.map((m) => m.type),
    userMessageShape: shape(arr.find((m) => m.type === 'user')),
  });

  const targetId = arr.find((m) => m.type === 'user') ? arr.find((m) => m.type === 'user').id : null;
  if (targetId) {
    const one = await call('GET', `/api/session/${enc(s.id)}/message/${enc(targetId)}`);
    out.cases.push({ where: 'GET single message', status: one.status, responseBytes: one.bytes, shape: shape(one.json && one.json.data) });
  }
  // attachment-only message (no text) is rejected; near-empty text with two files is the smallest legal carrier
  const tiny = await call('POST', `/api/session/${enc(s.id)}/prompt`, { text: ' ', files: [{ uri: uri(p2) }], delivery: 'steer' });
  out.cases.push({ where: 'whitespace text + one file', status: tiny.status, shape: shape(tiny.json && tiny.json.data), responseBytes: tiny.bytes });
  out.note = 'base64 content is never stored in this evidence; only lengths and key paths';
  await call('DELETE', `/api/session/${enc(s.id)}`);
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(JSON.stringify(out.cases.map((c) => ({ where: c.where, status: c.status, bytes: c.responseBytes, topKeys: c.shape && c.shape.topKeys, hasTopFiles: c.shape && c.shape.hasTopFiles, hasPayload: c.shape && c.shape.hasPayload, payloadFiles: c.shape && c.shape.payloadFiles ? 'yes' : 'no' })), null, 1));
})();
