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

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 15000 }, (res) => {
      let d = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { d += c; });
      res.on('end', () => {
        let json;
        try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; }
        resolve({ status: res.statusCode, body: d.split(reg.password).join('<REDACTED>'), json });
      });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;

(async () => {
  const out = { sanitizedAt: new Date().toISOString(), directory: A, steps: [] };
  const ids = {};
  for (const label of ['A2', 'B2']) {
    const r = await call('POST', '/api/session', { title: 'WIN-PROBE-SAME-DIR-' + label, location: { directory: A } });
    ids[label] = r.json && r.json.data && r.json.data.id;
    out.steps.push({ step: 'session.create', label, status: r.status, id: ids[label], body: r.body });
  }
  const forms = {};
  for (const label of ['A2', 'B2']) {
    const r = await call('POST', `/api/session/${enc(ids[label])}/form`, { title: 'WIN-PROBE-SAME-DIR-FORM-' + label, fields: [{ key: 'pick', type: 'string', title: 'Pick', options: [{ value: 'x', label: 'X' }, { value: 'y', label: 'Y' }] }] });
    forms[label] = r.json && r.json.data && r.json.data.id;
    out.steps.push({ step: 'form.create', label, status: r.status, id: forms[label], body: r.body });
  }
  for (const label of ['A2', 'B2']) {
    const r = await call('GET', `/api/session/${enc(ids[label])}/form`);
    out.steps.push({ step: 'session.form.list', label, status: r.status, body: r.body });
  }
  for (let i = 0; i < 3; i++) {
    const r = await call('GET', `/api/session?directory=${enc(A)}`);
    out.steps.push({ step: 'session.list.repeat', sample: i + 1, status: r.status, count: r.json && r.json.data && r.json.data.length, ids: r.json && r.json.data ? r.json.data.map((x) => x.id) : undefined, body: r.body.slice(0, 4000) });
  }
  const view = await call('POST', `/api/session/${enc(ids.B2)}/view`, { idle: 0 });
  out.steps.push({ step: 'session.view.B2', status: view.status, body: view.body });
  for (const label of ['A2', 'B2']) {
    const r = await call('GET', `/api/session/${enc(ids[label])}/form`);
    out.steps.push({ step: 'session.form.list.after-view', label, status: r.status, body: r.body });
  }
  const active = await call('GET', '/api/session/active');
  out.steps.push({ step: 'session.active', status: active.status, body: active.body });
  const replyA2 = await call('POST', `/api/session/${enc(ids.A2)}/form/${enc(forms.A2)}/reply`, { answer: { pick: 'x' } });
  out.steps.push({ step: 'form.reply.A2', status: replyA2.status, body: replyA2.body });
  for (const label of ['A2', 'B2']) {
    const r = await call('GET', `/api/session/${enc(ids[label])}/form/${enc(forms[label])}`);
    out.steps.push({ step: 'form.get.after-A2-reply', label, status: r.status, body: r.body });
  }
  const cancelB2 = await call('DELETE', `/api/session/${enc(ids.B2)}/form/${enc(forms.B2)}?message=${enc('cancelled by same-dir probe')}`);
  out.steps.push({ step: 'form.cancel.B2', status: cancelB2.status, body: cancelB2.body });
  for (const label of ['A2', 'B2']) {
    const r = await call('GET', `/api/session/${enc(ids[label])}/form/${enc(forms[label])}`);
    out.steps.push({ step: 'form.get.final', label, status: r.status, body: r.body });
  }
  out.ids = ids;
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(JSON.stringify(ids, null, 2));
  for (const s of out.steps) console.log(`${s.step} ${s.label || ''} ${s.sample ? 'sample=' + s.sample : ''} status=${s.status} count=${s.count === undefined ? '' : s.count} ${(s.body || '').replace(/\n/g, ' ').slice(0, 280)}`);
})();
