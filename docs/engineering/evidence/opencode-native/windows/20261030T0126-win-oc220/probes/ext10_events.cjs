const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const DIR = path.join(root, 'project');

function call(method, reqPath, bodyArg) {
  return new Promise((resolve) => {
    const raw = bodyArg === undefined ? undefined : JSON.stringify(bodyArg);
    const headers = { authorization: auth, accept: 'application/json' };
    if (raw !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(raw); }
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 30000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, json: j, text: d.slice(0, 300) }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    if (raw !== undefined) r.write(raw);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'EXT10-' + Date.now(), startedAt: new Date().toISOString() };

function collect(pathname, headers, holdMs, activity) {
  return new Promise((resolve) => {
    const chunks = [];
    const t0 = Date.now();
    const hh = { authorization: auth, accept: 'text/event-stream' };
    if (headers) Object.assign(hh, headers);
    const req = http.request({ host: u.hostname, port: Number(u.port), path: pathname, method: 'GET', headers: hh, timeout: holdMs + 15000 }, (res) => {
      res.on('data', (c) => chunks.push(c.toString('utf8')));
      const finish = () => {
        req.destroy();
        const raw = chunks.join('');
        const evs = [];
        let heartbeats = 0;
        for (const block of raw.split('\n\n')) {
          if (!block.trim()) continue;
          if (block.startsWith(':')) { heartbeats++; continue; }
          let payload = null, sseId = null;
          for (const line of block.split('\n')) {
            if (line.startsWith('data:')) payload = line.slice(5).trim();
            else if (line.startsWith('id:')) sseId = line.slice(3).trim();
          }
          let j; try { j = JSON.parse(payload); } catch { }
          if (j) evs.push({ type: j.type, id: j.id, created: j.created, durable: j.durable || null, hasLocation: !!j.location, dataKeys: j.data ? Object.keys(j.data) : null });
        }
        resolve({ status: res.statusCode, ct: res.headers['content-type'], ms: Date.now() - t0, heartbeats, events: evs, types: evs.map((e) => e.type), raw: raw.slice(0, 260) });
      };
      (async () => { await activity(); await sleep(holdMs); finish(); })();
    });
    req.on('error', (e) => resolve({ error: String(e), types: [] }));
    req.end();
  });
}

(async () => {
  const s = await call('POST', '/api/session', { title: 'ext10-events', location: { directory: DIR }, permissions: [{ action: 'shell', resource: '*', effect: 'ask' }] });
  const sid = s.json.data.id;
  out.session = sid;

  // A. permission lifecycle events
  const permActivity = async () => {
    await call('POST', `/api/session/${enc(sid)}/permission`, { action: 'shell', resources: ['cat evt1.txt'], save: ['cat evt1.txt'] });
    const p = await call('GET', `/api/session/${enc(sid)}/permission`);
    const list = Array.isArray(p.json && p.json.data) ? p.json.data : [];
    out.pendingAtProbe = list.length;
    await sleep(2500);
    if (list.length) await call('POST', `/api/session/${enc(sid)}/permission/${enc(list[0].id)}/reply`, { decision: 'once' });
    await sleep(2500);
  };
  out.permissionEvents = await collect('/api/event', null, 6000, permActivity);
  out.permissionEventTypes = out.permissionEvents.types;

  // B. form + message + state events, plus seq monotonicity per session
  const formActivity = async () => {
    const f = await call('POST', `/api/session/${enc(sid)}/form`, { title: 'evt-form', fields: [{ key: 'q0', type: 'string', required: true }] });
    const fid = f.json.data.id;
    await sleep(800);
    await call('POST', `/api/session/${enc(sid)}/form/${enc(fid)}/reply`, { answer: { q0: 'x' } });
    await sleep(800);
    await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'EVT-SYN' });
    await sleep(1500);
    await call('PATCH', `/api/session/${enc(sid)}`, { title: 'evt-renamed' });
    await sleep(800);
    await call('DELETE', `/api/session/${enc(sid)}/form/${enc(fid)}`).catch(() => { });
    await sleep(1500);
  };
  const formRun = await collect('/api/event', null, 8000, formActivity);
  out.formEvents = { types: formRun.types, heartbeats: formRun.heartbeats, ms: formRun.ms, durableSeqs: formRun.events.filter((e) => e.durable).map((e) => ({ t: e.type, agg: e.durable.aggregateID.slice(0, 12), seq: e.durable.seq })) };

  // C. does the stream accept location scoping?
  const scoped = await collect('/api/event?' + enc('location[directory]') + '=' + enc(DIR), null, 3000, async () => { await sleep(500); });
  out.locationScoped = { status: scoped.status, note: scoped.status !== 200 ? String(scoped.raw).slice(0, 200) : 'stream opened', types: scoped.types };

  // D. types filter with real type names
  const single = await collect('/api/event?types=' + enc('session.inbox.delivered'), null, 3000, async () => { await sleep(500); });
  out.typesSingle = { status: single.status, bodyIfError: single.status !== 200 ? String(single.raw).slice(0, 220) : null, types: single.types };

  // E. Last-Event-ID replay attempt using a real event id
  const realId = formRun.events.length ? formRun.events[formRun.events.length - 1].id : null;
  const after = await collect('/api/event', { 'last-event-id': realId }, 4000, async () => {
    await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'AFTER-REPLAY-PING' });
    await sleep(1500);
  });
  out.lastEventId = { sentId: realId, types: after.types, replayedCount: after.types.filter((t) => t !== 'server.connected').length };

  // F. durable seq: does a second read start from a higher seq (i.e. is seq usable for gap detection)?
  const seqs = [];
  for (const e of formRun.events.concat(after.events)) if (e.durable) seqs.push({ agg: e.durable.aggregateID, seq: e.durable.seq, type: e.type });
  const byAgg = {};
  for (const x of seqs) { (byAgg[x.agg] = byAgg[x.agg] || []).push(x.seq); }
  out.durableByAggregate = Object.fromEntries(Object.entries(byAgg).map(([k, v]) => [k.slice(0, 14), v]));
  out.durableVersionField = seqs.length ? 'version present' : 'none';

  await call('DELETE', `/api/session/${enc(sid)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('permTypes=' + JSON.stringify(out.permissionEventTypes));
  console.log('formTypes=' + JSON.stringify(out.formEvents.types));
  console.log('lastEventId=' + JSON.stringify(out.lastEventId.types));
})();
