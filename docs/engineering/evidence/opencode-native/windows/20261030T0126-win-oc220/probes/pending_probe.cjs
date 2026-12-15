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
const B = path.join(root, '测试 项目', 'proj-b');
const sessionProbe = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'logs', 'session_probe.json'), 'utf8'));
const sessA = sessionProbe.created.find((x) => x.label === 'A').id;
const sessB = sessionProbe.created.find((x) => x.label === 'B').id;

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
const loc = (d) => 'location%5Bdirectory%5D=' + enc(d);

(async () => {
  const out = { sanitizedAt: new Date().toISOString(), sessA, sessB, steps: [] };
  const formBodies = {
    A: { title: 'WIN-PROBE-FORM-A', fields: [{ key: 'choice', type: 'string', title: 'Pick one', options: [{ value: 'alpha', label: 'Alpha' }, { value: 'beta', label: 'Beta' }] }] },
    B: { title: 'WIN-PROBE-FORM-B', fields: [{ key: 'choice', type: 'string', title: 'Pick one', options: [{ value: 'alpha', label: 'Alpha' }, { value: 'beta', label: 'Beta' }] }] },
  };
  for (const [label, sess, body] of [['A', sessA, formBodies.A], ['B', sessB, formBodies.B]]) {
    const r = await call('POST', `/api/session/${enc(sess)}/form`, body);
    out.steps.push({ step: 'form.create', label, status: r.status, body: r.body });
    out['form' + label] = r.json && r.json.data && r.json.data.id;
  }
  const permBodies = {
    A: { action: 'read', resources: [path.join(A, 'probe-file.txt')], source: { type: 'tool', messageID: 'msg_win_probe_a', id: 'tool_win_probe_a' } },
    B: { action: 'read', resources: [path.join(B, 'probe-file.txt')], source: { type: 'tool', messageID: 'msg_win_probe_b', id: 'tool_win_probe_b' } },
  };
  for (const [label, sess, body] of [['A', sessA, permBodies.A], ['B', sessB, permBodies.B]]) {
    const r = await call('POST', `/api/session/${enc(sess)}/permission`, body);
    out.steps.push({ step: 'permission.create', label, status: r.status, body: r.body });
    out['perm' + label] = r.json && r.json.data && r.json.data.id;
  }

  for (const [label, sess] of [['A', sessA], ['B', sessB]]) {
    for (const [kind, p] of [
      ['session.form.list', `/api/session/${enc(sess)}/form`],
      ['session.permission.list', `/api/session/${enc(sess)}/permission`],
      ['location.form.list', `/api/form?${loc(label === 'A' ? A : B)}`],
      ['location.permission.list', `/api/permission/request?${loc(label === 'A' ? A : B)}`],
    ]) {
      const r = await call('GET', p);
      out.steps.push({ step: kind, label, status: r.status, body: r.body });
    }
  }
  for (const [kind, p] of [['global.form.list', '/api/form'], ['global.permission.list', '/api/permission/request']]) {
    const r = await call('GET', p);
    out.steps.push({ step: kind, label: 'no-param', status: r.status, body: r.body });
  }

  // Form replies: A answers, B cancels; then verify terminal state and repeat (FormAlreadySettledError).
  const replyA = await call('POST', `/api/session/${enc(sessA)}/form/${enc(out.formA)}/reply`, { answer: { choice: 'alpha' } });
  out.steps.push({ step: 'form.reply', label: 'A', requestBody: { answer: { choice: 'alpha' } }, status: replyA.status, body: replyA.body });
  const getA = await call('GET', `/api/session/${enc(sessA)}/form/${enc(out.formA)}`);
  out.steps.push({ step: 'form.get.after-reply', label: 'A', status: getA.status, body: getA.body });
  const againA = await call('POST', `/api/session/${enc(sessA)}/form/${enc(out.formA)}/reply`, { answer: { choice: 'beta' } });
  out.steps.push({ step: 'form.reply.again', label: 'A', status: againA.status, body: againA.body });
  const cancelB = await call('DELETE', `/api/session/${enc(sessB)}/form/${enc(out.formB)}?message=${enc('cancelled by probe')}`);
  out.steps.push({ step: 'form.cancel', label: 'B', status: cancelB.status, body: cancelB.body });
  const getB = await call('GET', `/api/session/${enc(sessB)}/form/${enc(out.formB)}`);
  out.steps.push({ step: 'form.get.after-cancel', label: 'B', status: getB.status, body: getB.body });

  // Permission replies: A once, B reject; verify terminal state and repeat.
  const permReplyA = await call('POST', `/api/session/${enc(sessA)}/permission/${enc(out.permA)}/reply`, { decision: 'once' });
  out.steps.push({ step: 'permission.reply', label: 'A', requestBody: { decision: 'once' }, status: permReplyA.status, body: permReplyA.body });
  const permGetA = await call('GET', `/api/session/${enc(sessA)}/permission/${enc(out.permA)}`);
  out.steps.push({ step: 'permission.get.after-reply', label: 'A', status: permGetA.status, body: permGetA.body });
  const permAgainA = await call('POST', `/api/session/${enc(sessA)}/permission/${enc(out.permA)}/reply`, { decision: 'reject' });
  out.steps.push({ step: 'permission.reply.again', label: 'A', status: permAgainA.status, body: permAgainA.body });
  const permReplyB = await call('POST', `/api/session/${enc(sessB)}/permission/${enc(out.permB)}/reply`, { decision: 'reject' });
  out.steps.push({ step: 'permission.reply', label: 'B', requestBody: { decision: 'reject' }, status: permReplyB.status, body: permReplyB.body });
  const permGetB = await call('GET', `/api/session/${enc(sessB)}/permission/${enc(out.permB)}`);
  out.steps.push({ step: 'permission.get.after-reply', label: 'B', status: permGetB.status, body: permGetB.body });

  for (const [kind, p] of [
    ['after.session.form.list.A', `/api/session/${enc(sessA)}/form`],
    ['after.session.form.list.B', `/api/session/${enc(sessB)}/form`],
    ['after.session.permission.list.A', `/api/session/${enc(sessA)}/permission`],
    ['after.session.permission.list.B', `/api/session/${enc(sessB)}/permission`],
    ['after.global.form.list', '/api/form'],
    ['after.global.permission.list', '/api/permission/request'],
    ['after.location.form.list.A', `/api/form?${loc(A)}`],
    ['after.location.form.list.B', `/api/form?${loc(B)}`],
    ['after.location.permission.list.A', `/api/permission/request?${loc(A)}`],
    ['after.location.permission.list.B', `/api/permission/request?${loc(B)}`],
  ]) {
    const r = await call('GET', p);
    out.steps.push({ step: kind, status: r.status, body: r.body });
  }

  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(JSON.stringify({ sessA, sessB, formA: out.formA, formB: out.formB, permA: out.permA, permB: out.permB }, null, 2));
  for (const s of out.steps) console.log(`${s.step} ${s.label || ''} status=${s.status} ${(s.body || '').replace(/\n/g, ' ').slice(0, 260)}`);
})();
