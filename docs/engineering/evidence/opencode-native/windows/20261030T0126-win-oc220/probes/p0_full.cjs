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
const marker = 'P0-' + Date.now();
fs.mkdirSync(A, { recursive: true });
fs.writeFileSync(path.join(A, 'probe-attach.txt'), marker + ' attachment line\n');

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
const q = (params) => new URLSearchParams(params).toString();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'P0-' + marker, startedAt: new Date().toISOString(), root, A, sections: {} };

async function createSession(title, withModel = true) {
  const body = { title, location: { directory: A } };
  if (withModel) body.model = { id: 'big-pickle', providerID: 'opencode' };
  const r = await call('POST', '/api/session', body);
  return { r, id: r.json && r.json.data && r.json.data.id };
}
async function createForm(session, title, fields) {
  const r = await call('POST', `/api/session/${enc(session)}/form`, { title, fields });
  return { r, id: r.json && r.json.data && r.json.data.id };
}
async function getForm(session, id) {
  return call('GET', `/api/session/${enc(session)}/form/${enc(id)}`);
}
async function replyForm(session, id, answer) {
  return call('POST', `/api/session/${enc(session)}/form/${enc(id)}/reply`, { answer });
}
async function cancelForm(session, id, message) {
  return call('DELETE', `/api/session/${enc(session)}/form/${enc(id)}?message=${enc(message)}`);
}
function rec(section, name, r, extra) {
  const entry = { name, status: r.status, ms: r.ms, error: r.error, body: (r.body || '').slice(0, 1200), ...extra };
  out.sections[section].push(entry);
  console.log(`${section}.${name} status=${r.status} ${(r.body || r.error || '').replace(/\n/g, ' ').slice(0, 220)}`);
  return entry;
}
async function formCase(section, name, fields, answer, thenValid, thenCancel) {
  const c = await createForm(out.sess, `P0-${section}-${name}-${marker}`, fields);
  out.sections[section].push({ name: name + '.create', status: c.r.status, id: c.id, body: c.r.body.slice(0, 800) });
  if (!c.id) return;
  const rp = await replyForm(out.sess, c.id, answer);
  rec(section, name + '.reply', rp, { formID: c.id, answer });
  const g = await getForm(out.sess, c.id);
  rec(section, name + '.state', g, { state: g.json && g.json.data && g.json.data.state });
  if (thenValid) {
    const rv = await replyForm(out.sess, c.id, thenValid);
    rec(section, name + '.valid', rv, { answer: thenValid });
    const gv = await getForm(out.sess, c.id);
    rec(section, name + '.validState', gv, { state: gv.json && gv.json.data && gv.json.data.state });
  } else if (thenCancel) {
    const rc = await cancelForm(out.sess, c.id, 'p0 cleanup');
    rec(section, name + '.cancel', rc);
  }
  return c.id;
}

async function sseCollect(ms) {
  return new Promise((resolve) => {
    const events = [];
    const req = http.request({ host, port, path: '/api/event', method: 'GET', headers: { authorization: auth, accept: 'text/event-stream' }, timeout: 0 }, (res) => {
      let buf = '';
      res.setEncoding('utf8');
      res.on('data', (chunk) => {
        buf += chunk;
        let idx;
        while ((idx = buf.indexOf('\n')) >= 0) {
          const line = buf.slice(0, idx).replace(/\r$/, '');
          buf = buf.slice(idx + 1);
          if (line.startsWith('data:')) {
            try { events.push(JSON.parse(line.slice(5).trim())); } catch {}
          }
        }
      });
      setTimeout(() => { req.destroy(); resolve({ status: res.statusCode, events }); }, ms);
    });
    req.on('error', (e) => resolve({ error: String(e), events }));
    req.end();
  });
}

(async () => {
  const s = await createSession('P0-FORM-SESSION-' + marker, true);
  out.sess = s.id;
  out.sections.formMatrix = [];
  out.sections.formMatrix.push({ name: 'session.create', status: s.r.status, id: s.id, body: s.r.body.slice(0, 800) });

  const R = [{ key: 'q0', type: 'string', title: 'Q0', required: true }];
  const O = [{ key: 'q1', type: 'string', title: 'Q1' }];
  const RO = [{ key: 'q0', type: 'string', title: 'Q0', required: true }, { key: 'q1', type: 'string', title: 'Q1' }];
  const H = [{ key: 'q2', type: 'string', title: 'Q2', required: true, hidden: true }];
  const W = [
    { key: 'q0', type: 'string', title: 'Q0', required: true },
    { key: 'q1', type: 'string', title: 'Q1', required: true, when: [{ key: 'q0', op: 'eq', value: 'yes' }] },
  ];
  const M2 = [{ key: 'q0', type: 'string', title: 'Q0', required: true }, { key: 'q1', type: 'string', title: 'Q1', required: true }];

  await formCase('formMatrix', 'required-missing', R, {}, { q0: 'x' }, false);
  await formCase('formMatrix', 'optional-missing', O, {}, null, false);
  await formCase('formMatrix', 'required-plus-optional', RO, { q0: 'x' }, null, false);
  await formCase('formMatrix', 'hidden-required-missing', H, {}, { q2: 'x' }, false);
  await formCase('formMatrix', 'when-inactive-omit', W, { q0: 'no' }, null, false);
  await formCase('formMatrix', 'when-active-missing', W, { q0: 'yes' }, { q0: 'yes', q1: 'x' }, false);
  await formCase('formMatrix', 'when-inactive-submit', W, { q0: 'no', q1: 'x' }, null, true);
  await formCase('formMatrix', 'empty-required', R, { q0: '' }, { q0: 'x' }, false);
  await formCase('formMatrix', 'unknown-key', R, { q0: 'x', qx: 'y' }, { q0: 'x' }, false);
  await formCase('formMatrix', 'wrong-type', R, { q0: 123 }, { q0: 'x' }, false);
  await formCase('formMatrix', 'mixed-no-partial', M2, { q0: 'x', q1: 123 }, { q0: 'x', q1: 'y' }, false);

  // Msg id strong association.
  out.sections.messageId = [];
  const m = await createSession('P0-MSG-SESSION-' + marker, true);
  out.sections.messageId.push({ name: 'session.create', status: m.r.status, id: m.id });
  const idSteer = 'msg_p0_' + marker + '_steer';
  const textSteer = 'P0-STEER-' + marker;
  const rSteer = await call('POST', `/api/session/${enc(m.id)}/prompt`, { id: idSteer, text: textSteer, delivery: 'steer', metadata: { probe: 'p0', kind: 'steer' } });
  rec('messageId', 'steer.prompt', rSteer, { id: idSteer });
  await sleep(500);
  const msgs1 = await call('GET', `/api/session/${enc(m.id)}/message?limit=50`);
  rec('messageId', 'steer.messages', msgs1, { found: msgs1.json && msgs1.json.data && msgs1.json.data.some((x) => x.id === idSteer), ids: msgs1.json && msgs1.json.data && msgs1.json.data.map((x) => x.id) });
  const inbox1 = await call('GET', `/api/session/${enc(m.id)}/inbox`);
  rec('messageId', 'steer.inbox', inbox1, { found: inbox1.json && inbox1.json.data && inbox1.json.data.some((x) => x.id === idSteer), ids: inbox1.json && inbox1.json.data && inbox1.json.data.map((x) => x.id) });

  const idQueue = 'msg_p0_' + marker + '_queue';
  const rQueue = await call('POST', `/api/session/${enc(m.id)}/prompt`, { id: idQueue, text: 'P0-QUEUE-' + marker, delivery: 'queue', metadata: { probe: 'p0', kind: 'queue' } });
  rec('messageId', 'queue.prompt', rQueue, { id: idQueue });
  const inbox2 = await call('GET', `/api/session/${enc(m.id)}/inbox`);
  rec('messageId', 'queue.inbox', inbox2, { found: inbox2.json && inbox2.json.data && inbox2.json.data.some((x) => x.id === idQueue), ids: inbox2.json && inbox2.json.data && inbox2.json.data.map((x) => x.id) });
  if (inbox2.json && Array.isArray(inbox2.json.data)) for (const it of inbox2.json.data) {
    const d = await call('DELETE', `/api/session/${enc(m.id)}/inbox/${enc(it.id)}`);
    rec('messageId', 'queue.cancel', d, { inboxID: it.id });
  }
  const idA = 'msg_p0_' + marker + '_same_a';
  const idB = 'msg_p0_' + marker + '_same_b';
  const sameText = 'P0-SAME-TEXT-' + marker;
  const rA = await call('POST', `/api/session/${enc(m.id)}/prompt`, { id: idA, text: sameText, delivery: 'steer' });
  rec('messageId', 'same.a', rA, { id: idA });
  const rB = await call('POST', `/api/session/${enc(m.id)}/prompt`, { id: idB, text: sameText, delivery: 'steer' });
  rec('messageId', 'same.b', rB, { id: idB });
  await sleep(700);
  const msgs2 = await call('GET', `/api/session/${enc(m.id)}/message?limit=100`);
  rec('messageId', 'same.messages', msgs2, { ids: msgs2.json && msgs2.json.data && msgs2.json.data.map((x) => x.id), both: msgs2.json && msgs2.json.data && [idA, idB].every((id) => msgs2.json.data.some((x) => x.id === id)) });

  // Synthetic messages + pagination.
  out.sections.pagination = [];
  const p = await createSession('P0-PAGE-SESSION-' + marker, false);
  out.sections.pagination.push({ name: 'session.create', status: p.r.status, id: p.id });
  for (let i = 0; i < 5; i++) {
    const r = await call('POST', `/api/session/${enc(p.id)}/synthetic`, { text: `P0-SYN-${marker}-${i}`, description: 'p0', metadata: { probe: 'p0', i }, resume: false });
    rec('pagination', 'synthetic.' + i, r, { id: r.json && r.json.data && r.json.data.id });
  }
  await sleep(300);
  let page = await call('GET', `/api/session/${enc(p.id)}/message?limit=2&order=asc`);
  rec('pagination', 'page1', page, { ids: page.json && page.json.data && page.json.data.map((x) => x.id), cursor: page.json && page.json.cursor });
  const seen = [];
  let cursor = page.json && page.json.cursor && page.json.cursor.next;
  let pages = 0;
  while (cursor && pages < 10) {
    pages++;
    const r = await call('GET', `/api/session/${enc(p.id)}/message?limit=2&order=asc&cursor=${enc(cursor)}`);
    rec('pagination', 'page' + (pages + 1), r, { ids: r.json && r.json.data && r.json.data.map((x) => x.id), cursor: r.json && r.json.cursor });
    if (r.json && Array.isArray(r.json.data)) seen.push(...r.json.data.map((x) => x.id));
    cursor = r.json && r.json.cursor && r.json.cursor.next;
  }
  out.sections.pagination.push({ name: 'pagination.summary', total: seen.length, unique: new Set(seen).size, ids: seen });
  if (page.json && page.json.cursor && page.json.cursor.next) {
    const bad = await call('GET', `/api/session/${enc(p.id)}/message?limit=2&order=asc&cursor=${enc(page.json.cursor.next)}`);
    rec('pagination', 'cursor+order', bad);
  }

  // Prompt attachments.
  out.sections.attachments = [];
  const at = await createSession('P0-ATTACH-SESSION-' + marker, true);
  out.sections.attachments.push({ name: 'session.create', status: at.r.status, id: at.id });
  const attachPath = path.join(A, 'probe-attach.txt');
  const fileUrl = pathToFileURL(attachPath).href;
  const b64 = Buffer.from(fs.readFileSync(attachPath)).toString('base64');
  const shapes = [
    ['file-uri', [{ data: b64, mime: 'text/plain', source: { type: 'uri', uri: fileUrl } }]],
    ['bare-path', [{ data: b64, mime: 'text/plain', source: { type: 'uri', uri: attachPath } }]],
    ['inline', [{ data: b64, mime: 'text/plain', source: { type: 'inline' } }]],
    ['uri-only', [{ uri: fileUrl }]],
  ];
  for (const [name, files] of shapes) {
    const r = await call('POST', `/api/session/${enc(at.id)}/prompt`, { text: 'P0-ATTACH-' + name + '-' + marker, delivery: 'queue', files });
    rec('attachments', name, r, { fileUrl, attachPath });
    if (r.json && r.json.data && r.json.data.id) {
      const d = await call('DELETE', `/api/session/${enc(at.id)}/inbox/${enc(r.json.data.id)}`);
      rec('attachments', name + '.cancel', d, { inboxID: r.json.data.id });
    }
  }

  // Agent list/switch + interrupt idle.
  out.sections.m9m5 = [];
  const al = await call('GET', `/api/agent?${q({ 'location[directory]': A })}`);
  rec('m9m5', 'agent.list', al, { ids: al.json && al.json.data && al.json.data.map((x) => x.id) });
  const agentID = al.json && al.json.data && al.json.data.find((x) => x.id === 'build') ? 'build' : (al.json && al.json.data && al.json.data[0] && al.json.data[0].id);
  if (agentID) {
    const sw = await call('POST', `/api/session/${enc(s.id)}/agent`, { agent: agentID });
    rec('m9m5', 'agent.switch', sw, { agent: agentID });
    const sg = await call('GET', `/api/session/${enc(s.id)}`);
    rec('m9m5', 'session.agent', sg, { agent: sg.json && sg.json.data && sg.json.data.agent });
  }
  const intr = await call('POST', `/api/session/${enc(s.id)}/interrupt`);
  rec('m9m5', 'interrupt.idle', intr);
  const ir = await call('POST', `/api/session/${enc(s.id)}/prompt`, { text: 'P0-INTERRUPT-' + marker, delivery: 'steer' });
  rec('m9m5', 'interrupt.prompt', ir);
  const intr2 = await call('POST', `/api/session/${enc(s.id)}/interrupt`);
  rec('m9m5', 'interrupt.running-attempt', intr2);

  // SSE reconnect/no replay.
  out.sections.sse = [];
  const first = await sseCollect(1500);
  out.sections.sse.push({ name: 'initial', status: first.status, types: first.events.map((e) => e.type) });
  const fReplay = await createForm(out.sess, 'P0-SSE-REPLAY-' + marker, R);
  out.sections.sse.push({ name: 'form-created-while-disconnected', status: fReplay.r.status, id: fReplay.id });
  const second = await sseCollect(2500);
  out.sections.sse.push({ name: 'reconnect', status: second.status, types: second.events.map((e) => e.type), replayedFormCreated: second.events.some((e) => e.type === 'form.created' && e.data && e.data.form && e.data.form.id === fReplay.id) });
  const live = sseCollect(2000);
  const fLive = await createForm(out.sess, 'P0-SSE-LIVE-' + marker, R);
  const liveRes = await live;
  out.sections.sse.push({ name: 'live-control', status: liveRes.status, types: liveRes.events.map((e) => e.type), sawLiveForm: liveRes.events.some((e) => e.type === 'form.created' && e.data && e.data.form && e.data.form.id === fLive.id), formID: fLive.id });
  // Cleanup the forms created for SSE.
  for (const id of [fReplay.id, fLive.id]) if (id) { const c = await cancelForm(out.sess, id, 'p0 sse cleanup'); out.sections.sse.push({ name: 'cancel.' + id, status: c.status }); }

  out.finishedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('DONE ' + outFile);
})();
