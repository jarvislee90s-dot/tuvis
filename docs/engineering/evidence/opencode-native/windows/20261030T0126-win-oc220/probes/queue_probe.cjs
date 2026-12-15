const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const port = Number(new URL(reg.url).port);
const host = new URL(reg.url).hostname;
const A = path.join(root, '测试 项目', 'proj-a');
const marker = 'WIN-PROBE-QUEUE-' + Date.now();

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 15000 }, (res) => {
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

(async () => {
  const out = { sanitizedAt: new Date().toISOString(), marker, steps: [] };
  const create = await call('POST', '/api/session', { title: 'WIN-PROBE-QUEUE-SESSION', location: { directory: A }, model: { id: 'big-pickle', providerID: 'opencode' } });
  const sess = create.json && create.json.data && create.json.data.id;
  out.sess = sess;
  out.steps.push({ step: 'session.create', status: create.status, id: sess, body: create.body });

  const first = await call('POST', `/api/session/${enc(sess)}/prompt`, { text: marker + '-BLOCKER: Reply with BLOCKER only.', delivery: 'steer' });
  out.steps.push({ step: 'prompt.steer', status: first.status, ms: first.ms, body: first.body });

  const queued = await call('POST', `/api/session/${enc(sess)}/prompt`, { text: marker + '-QUEUED-CANCEL-ME', delivery: 'queue' });
  out.steps.push({ step: 'prompt.queue', status: queued.status, ms: queued.ms, id: queued.json && queued.json.data && queued.json.data.id, body: queued.body });

  let inboxBefore;
  for (let i = 0; i < 10; i++) {
    const ib = await call('GET', `/api/session/${enc(sess)}/inbox`);
    inboxBefore = ib;
    if (ib.json && Array.isArray(ib.json.data) && ib.json.data.length) break;
    await sleep(200);
  }
  out.steps.push({ step: 'inbox.before-cancel', status: inboxBefore.status, body: inboxBefore.body });

  const inboxID = queued.json && queued.json.data && queued.json.data.id;
  let del;
  if (inboxID) {
    del = await call('DELETE', `/api/session/${enc(sess)}/inbox/${enc(inboxID)}`);
    out.steps.push({ step: 'inbox.cancel', status: del.status, body: del.body });
  }
  const inboxAfter = await call('GET', `/api/session/${enc(sess)}/inbox`);
  out.steps.push({ step: 'inbox.after-cancel', status: inboxAfter.status, body: inboxAfter.body });
  const msgs = await call('GET', `/api/session/${enc(sess)}/message?limit=50`);
  out.steps.push({ step: 'message.list.after-cancel', status: msgs.status, body: msgs.body.slice(0, 8000) });
  const sg = await call('GET', `/api/session/${enc(sess)}`);
  out.steps.push({ step: 'session.get.after-cancel', status: sg.status, body: sg.body.slice(0, 3000) });
  const del2 = await call('DELETE', `/api/session/${enc(sess)}/inbox/${enc(inboxID || 'missing')}`);
  out.steps.push({ step: 'inbox.cancel.repeat', status: del2.status, body: del2.body });

  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(JSON.stringify({ sess, queuedID: inboxID }, null, 2));
  for (const s of out.steps) console.log(`${s.step} status=${s.status} ms=${s.ms || ''} ${(s.body || '').replace(/\n/g, ' ').slice(0, 300)}`);
})();
