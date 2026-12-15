const fs = require('fs');
const path = require('path');
const http = require('http');
const { pathToFileURL } = require('url');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const host = new URL(reg.url).hostname;
const port = Number(new URL(reg.url).port);
const A = path.join(root, '测试 项目', 'proj-a');
const attachPath = path.join(A, 'probe-attach.txt');
const fileUrl = pathToFileURL(attachPath).href;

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
        let json;
        try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; }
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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { startedAt: new Date().toISOString(), root, sections: {} };

(async () => {
  // 1. Same-text twice / metadata / inbox state after delay.
  const prev = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'logs', 'p0_full.json'), 'utf8'));
  const msgSession = prev.sections.messageId.find((x) => x.name === 'session.create').id;
  out.sections.messageRecheck = [];
  await sleep(1500);
  const msgs = await call('GET', `/api/session/${enc(msgSession)}/message?limit=100`);
  out.sections.messageRecheck.push({ name: 'messages', status: msgs.status, ids: msgs.json && msgs.json.data && msgs.json.data.map((x) => x.id), data: msgs.json && msgs.json.data });
  const inbox = await call('GET', `/api/session/${enc(msgSession)}/inbox`);
  out.sections.messageRecheck.push({ name: 'inbox', status: inbox.status, ids: inbox.json && inbox.json.data && inbox.json.data.map((x) => x.id), data: inbox.json && inbox.json.data });
  const targetA = 'msg_p0_' + prev.runId.replace('P0-', '') + '_same_a';
  const targetB = 'msg_p0_' + prev.runId.replace('P0-', '') + '_same_b';
  out.sections.messageRecheck.push({ name: 'targets', targetA, targetB, inMessages: msgs.json && msgs.json.data && [targetA, targetB].filter((id) => msgs.json.data.some((x) => x.id === id)), inInbox: inbox.json && inbox.json.data && [targetA, targetB].filter((id) => inbox.json.data.some((x) => x.id === id)) });
  for (const it of (inbox.json && inbox.json.data) || []) {
    if (String(it.id).includes('same_') || String(it.id).includes('queue')) {
      const d = await call('DELETE', `/api/session/${enc(msgSession)}/inbox/${enc(it.id)}`);
      out.sections.messageRecheck.push({ name: 'cleanup.' + it.id, status: d.status });
    }
  }

  // 2. Pagination using shell messages (no model).
  out.sections.pagination2 = [];
  const pageSession = prev.sections.pagination.find((x) => x.name === 'session.create').id;
  for (let i = 0; i < 5; i++) {
    const r = await call('POST', `/api/session/${enc(pageSession)}/shell`, { command: `echo P0-PAGE-${i}` });
    out.sections.pagination2.push({ name: 'shell.' + i, status: r.status });
  }
  await sleep(1000);
  let first = await call('GET', `/api/session/${enc(pageSession)}/message?limit=2&order=asc`);
  out.sections.pagination2.push({ name: 'page1', status: first.status, ids: first.json && first.json.data && first.json.data.map((x) => x.id), cursor: first.json && first.json.cursor, body: first.body.slice(0, 1200) });
  const ids = [];
  let cursor = first.json && first.json.cursor && first.json.cursor.next;
  let n = 0;
  while (cursor && n < 10) {
    n++;
    const r = await call('GET', `/api/session/${enc(pageSession)}/message?limit=2&order=asc&cursor=${enc(cursor)}`);
    out.sections.pagination2.push({ name: 'page' + (n + 1), status: r.status, ids: r.json && r.json.data && r.json.data.map((x) => x.id), cursor: r.json && r.json.cursor });
    if (r.json && Array.isArray(r.json.data)) ids.push(...r.json.data.map((x) => x.id));
    cursor = r.json && r.json.cursor && r.json.cursor.next;
  }
  out.sections.pagination2.push({ name: 'summary', firstCount: first.json && first.json.data && first.json.data.length, restCount: ids.length, total: (first.json && first.json.data ? first.json.data.length : 0) + ids.length, unique: new Set([...(first.json && first.json.data ? first.json.data.map((x) => x.id) : []), ...ids]).size });
  if (first.json && first.json.cursor && first.json.cursor.next) {
    const bad = await call('GET', `/api/session/${enc(pageSession)}/message?limit=2&order=asc&cursor=${enc(first.json.cursor.next)}`);
    out.sections.pagination2.push({ name: 'cursor+order', status: bad.status, body: bad.body.slice(0, 600) });
  }

  // 3. Attachment URI shapes.
  out.sections.attachments2 = [];
  const c = await call('POST', '/api/session', { title: 'P0-ATTACH2-' + Date.now(), location: { directory: A }, model: { id: 'big-pickle', providerID: 'opencode' } });
  const s = c.json && c.json.data && c.json.data.id;
  out.sections.attachments2.push({ name: 'session.create', status: c.status, id: s });
  const shapes = [
    ['file-uri', { uri: fileUrl }],
    ['bare-windows-path', { uri: attachPath }],
    ['forward-slash-path', { uri: attachPath.replace(/\\/g, '/') }],
    ['file-uri-raw-spaces', { uri: fileUrl.replace(/%20/g, ' ') }],
  ];
  for (const [name, file] of shapes) {
    const r = await call('POST', `/api/session/${enc(s)}/prompt`, { text: 'P0-ATTACH2-' + name, delivery: 'queue', files: [file] });
    out.sections.attachments2.push({ name, status: r.status, body: r.body.slice(0, 1000) });
    if (r.json && r.json.data && r.json.data.id) {
      const d = await call('DELETE', `/api/session/${enc(s)}/inbox/${enc(r.json.data.id)}`);
      out.sections.attachments2.push({ name: name + '.cancel', status: d.status });
    }
  }

  // 4. Summary of SSE section from the first run.
  out.sections.sse = prev.sections.sse;
  out.finishedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  for (const [k, arr] of Object.entries(out.sections)) {
    if (k === 'sse') { console.log('SSE', JSON.stringify(arr)); continue; }
    for (const x of arr) console.log(`${k}.${x.name} status=${x.status} ${(x.body || '').replace(/\n/g, ' ').slice(0, 220)}`);
  }
  console.log('DONE ' + outFile);
})();
