const fs = require('fs');
const path = require('path');
const http = require('http');
const zlib = require('zlib');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const host = new URL(reg.url).hostname;
const port = Number(new URL(reg.url).port);
const DIR = path.join(root, 'project');

function call(method, reqPath, body, authHeader) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { accept: 'application/json' };
    if (authHeader !== null) headers.authorization = authHeader || auth;
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 40000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json, text: d }); });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'EXT6-' + Date.now(), startedAt: new Date().toISOString(), sections: {} };

function parseSse(raw) {
  const events = [];
  for (const block of raw.split('\n\n')) {
    if (!block.trim()) continue;
    const e = {};
    for (const line of block.split('\n')) {
      if (line.startsWith('event:')) e.event = line.slice(6).trim();
      else if (line.startsWith('id:')) e.sseId = line.slice(3).trim();
      else if (line.startsWith('retry:')) e.retry = line.slice(6).trim();
      else if (line.startsWith('data:')) e.payload = line.slice(5).trim();
    }
    try { e.json = JSON.parse(e.payload); } catch { }
    if (e.json) { e.type = e.json.type; e.id = e.json.id; e.durable = e.json.durable; e.created = e.json.created; e.location = e.json.location; }
    events.push(e);
  }
  return events;
}

async function newSession(t) {
  const r = await call('POST', '/api/session', { title: t, location: { directory: DIR } });
  return r.json.data.id;
}

(async () => {
  // ---------- A. cursor pagination shape ----------
  const sid = await newSession('ext6-cursor');
  const ids = [];
  const seedTrace = [];
  for (let i = 0; i < 12; i++) {
    // wait until the session is not running, so each synthetic lands as a message rather than queueing
    for (let w = 0; w < 12; w++) {
      const act = await call('GET', `/api/session/active?${enc('location[directory]')}=${enc(DIR)}`);
      const running = act.json && act.json.data && act.json.data[sid];
      if (!running) break;
      await sleep(500);
    }
    const r = await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'HIST-' + String(i).padStart(2, '0') });
    if (r.json && r.json.data) ids.push(r.json.data.id);
    seedTrace.push({ i, status: r.status, delivery: r.json && r.json.data ? r.json.data.delivery : null });
  }
  const preCount = await call('GET', `/api/session/${enc(sid)}/message?limit=50&order=asc`);
  const preInbox = await call('GET', `/api/session/${enc(sid)}/inbox`);
  out.sections.seed = {
    syntheticsCreated: ids.length,
    trace: seedTrace.slice(0, 4),
    messagesNow: preCount.json.data.length,
    messageTypes: preCount.json.data.map((m) => m.type),
    inboxNow: Array.isArray(preInbox.json && preInbox.json.data) ? preInbox.json.data.length : preInbox.json,
  };

  const p0 = await call('GET', `/api/session/${enc(sid)}/message?limit=3&order=asc`);
  out.sections.cursorRawShape = { status: p0.status, count: p0.json.data.length, cursorValue: p0.json.cursor, topKeys: Object.keys(p0.json), ids: p0.json.data.map((m) => m.id) };
  const decoded = {};
  for (const k of ['previous', 'next']) {
    if (p0.json.cursor && p0.json.cursor[k]) { try { decoded[k] = JSON.parse(Buffer.from(p0.json.cursor[k], 'base64').toString('utf8')); } catch (e) { decoded[k] = 'decode-fail:' + e.message; } }
  }
  out.sections.cursorDecoded = decoded;

  // walk with the correct deepObject form
  const walkPages = [];
  let nextToken = p0.json.cursor && p0.json.cursor.next ? p0.json.cursor.next : null;
  for (let page = 0; page < 10 && nextToken; page++) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?limit=3&cursor[next]=${nextToken}`);
    if (r.status !== 200) { walkPages.push({ page, status: r.status, error: String(r.text).slice(0, 140) }); break; }
    walkPages.push({ page, ids: r.json.data.map((m) => m.id), next: r.json.cursor ? r.json.cursor.next : null });
    const nn = r.json.cursor && r.json.cursor.next;
    if (!nn || nn === nextToken) { walkPages.push({ page, note: 'stop-token-stable' }); break; }
    nextToken = nn;
  }
  out.sections.cursorWalk = { pages: walkPages };
  const flatWalk = [p0.json.data.map((m) => m.id), ...walkPages.map((w) => w.ids || [])].flat();
  out.sections.cursorWalk.summary = { collected: flatWalk.length, unique: new Set(flatWalk).size };

  // hand-built cursor from a known message id (is the token forgeable?)
  const knownId = p0.json.data[0] ? p0.json.data[0].id : null;
  if (knownId) {
    const handmade = Buffer.from(JSON.stringify({ id: knownId, order: 'asc', direction: 'next' })).toString('base64');
    const hr = await call('GET', `/api/session/${enc(sid)}/message?limit=3&cursor[next]=${handmade}`);
    out.sections.handmadeCursor = { sent: handmade, knownId, status: hr.status, ids: hr.json && hr.json.data ? hr.json.data.map((m) => m.id) : null, error: hr.json && hr.json._tag ? hr.json.message : null };
    const bogus = Buffer.from(JSON.stringify({ id: 'msg_nonexistent_000', order: 'asc', direction: 'next' })).toString('base64');
    const br = await call('GET', `/api/session/${enc(sid)}/message?limit=3&cursor[next]=${bogus}`);
    out.sections.bogusCursor = { status: br.status, error: br.json && br.json._tag ? br.json._tag + ':' + br.json.message : String(br.text).slice(0, 120) };
    const withOrder = await call('GET', `/api/session/${enc(sid)}/message?limit=3&order=asc&cursor[next]=${handmade}`);
    out.sections.cursorPlusOrder = { status: withOrder.status, error: withOrder.json && withOrder.json._tag ? withOrder.json._tag + ':' + withOrder.json.message : null };
  }

  // concurrent writes during a walk
  const walkSid = await newSession('ext6-concurrent');
  const waitIdle = async (s2) => { for (let w = 0; w < 10; w++) { const a = await call('GET', `/api/session/active?${enc('location[directory]')}=${enc(DIR)}`); if (!(a.json && a.json.data && a.json.data[s2])) return; await sleep(400); } };
  for (let i = 0; i < 6; i++) { await waitIdle(walkSid); await call('POST', `/api/session/${enc(walkSid)}/synthetic`, { text: 'BASE-' + i }); }
  const interleave = [];
  let first = await call('GET', `/api/session/${enc(walkSid)}/message?limit=2&order=asc`);
  interleave.push({ step: 0, ids: first.json.data.map((m) => m.id), cursor: first.json.cursor });
  let token = first.json.cursor ? first.json.cursor.next : null;
  for (let i = 1; i < 6 && token; i++) {
    await call('POST', `/api/session/${enc(walkSid)}/synthetic`, { text: 'WRITE-DURING-' + i });
    const r = await call('GET', `/api/session/${enc(walkSid)}/message?limit=2&cursor[next]=${token}`);
    if (r.status !== 200) { interleave.push({ step: i, status: r.status, error: String(r.text).slice(0, 120) }); break; }
    interleave.push({ step: i, ids: r.json.data.map((m) => m.id), next: r.json.cursor ? r.json.cursor.next : null });
    const nn = r.json.cursor ? r.json.cursor.next : null;
    if (!nn || nn === token) break;
    token = nn;
  }
  const allNow = await call('GET', `/api/session/${enc(walkSid)}/message?limit=50&order=asc`);
  const flatAll = allNow.json.data.map((m) => m.id);
  const seenInWalk = interleave.flatMap((p) => p.ids || []);
  out.sections.concurrentPaging = { pages: interleave, totalNow: flatAll.length, collected: seenInWalk.length, unique: new Set(seenInWalk).size, missing: flatAll.filter((x) => !seenInWalk.includes(x)).length, inboxNow: (await call('GET', `/api/session/${enc(walkSid)}/inbox`)).json };


  // ---------- B. SSE taxonomy / durable / replay ----------
  const activity = [];
  const sse = await new Promise((resolve) => {
    const chunks = [];
    const req = http.request({ host, port, path: '/api/event', method: 'GET', headers: { authorization: auth, accept: 'text/event-stream' } }, (res) => {
      res.on('data', (c) => chunks.push(c.toString('utf8')));
      res.on('end', () => resolve(chunks.join('')));
      res.on('close', () => resolve(chunks.join('')));
      (async () => {
        await sleep(400);
        const f = await call('POST', `/api/session/${enc(sid)}/form`, { title: 'sse-tax', fields: [{ key: 'q0', type: 'string', required: true }] });
        const fid = f.json.data.id;
        await call('POST', `/api/session/${enc(sid)}/form/${enc(fid)}/reply`, { answer: { q0: 'ok' } });
        await call('POST', `/api/session/${enc(sid)}/permission`, { action: 'shell', resources: ['cat tax.txt'] });
        const pl = await call('GET', `/api/session/${enc(sid)}/permission`);
        if (pl.json && Array.isArray(pl.json.data) && pl.json.data.length) await call('POST', `/api/session/${enc(sid)}/permission/${enc(pl.json.data[0].id)}/reply`, { decision: 'reject' });
        await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'SSE-SYN' });
        await call('PATCH', `/api/session/${enc(sid)}`, { title: 'sse-renamed' });
        await call('POST', `/api/session/${enc(sid)}/agent`, { agent: 'plan' });
        await call('POST', `/api/session/${enc(sid)}/interrupt`, undefined);
        await sleep(4000);
        req.destroy();
      })();
    });
    req.on('error', (e) => resolve('ERROR ' + String(e)));
    req.end();
  });
  const evs = parseSse(typeof sse === 'string' ? sse : '');
  const counts = {};
  const samples = {};
  for (const e of evs) { if (e.type) { counts[e.type] = (counts[e.type] || 0) + 1; if (!samples[e.type]) samples[e.type] = { raw: e.payload ? e.payload.slice(0, 400) : null, sseId: e.sseId || null, durable: e.durable || null, hasEventLine: !!e.event }; } }
  out.sections.sse = {
    totalBlocks: evs.length,
    rawHead: typeof sse === 'string' ? sse.slice(0, 700) : null,
    counts,
    shapes: samples,
    anyRetryDirective: evs.some((e) => !!e.retry) ? evs.find((e) => e.retry).retry : null,
  };

  // types filter variants
  const variants = [
    { name: 'repeated', qs: 'types=session.idle&types=form.updated' },
    { name: 'single', qs: 'types=session.idle' },
    { name: 'comma', qs: 'types=session.idle,form.updated' },
    { name: 'brackets', qs: 'types[]=session.idle' },
  ];
  const filterResults = [];
  for (const v of variants) {
    const res = await new Promise((resolve) => {
      const chunks = [];
      const req = http.request({ host, port, path: '/api/event?' + v.qs, method: 'GET', headers: { authorization: auth, accept: 'text/event-stream' }, timeout: 6000 }, (res2) => {
        res2.on('data', (c) => chunks.push(c.toString('utf8')));
        const finish = (why) => { req.destroy(); const list = parseSse(chunks.join('')); resolve({ why, status: res2.statusCode, ct: res2.headers['content-type'], types: list.map((x) => x.type).filter(Boolean), body: res2.statusCode !== 200 ? chunks.join('').slice(0, 200) : null }); };
        (async () => { await sleep(300); await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'FILTER-PING' }); await sleep(2000); finish('timeout'); })();
      });
      req.on('error', (e) => resolve({ why: 'error:' + String(e), types: [] }));
      req.on('timeout', () => resolve({ why: 'req-timeout', types: parseSse(chunks.join('')).map((x) => x.type) }));
      req.end();
    });
    filterResults.push({ variant: v.name, qs: v.qs, ...res });
  }
  out.sections.typesFilter = filterResults;

  // ---------- C. attachments revisited (valid png + data:image) ----------
  function makePng(w, h) {
    const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
    const chunk = (type, data) => {
      const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
      const t = Buffer.from(type, 'ascii');
      const crc = Buffer.alloc(4);
      const table = []; for (let n = 0; n < 256; n++) { let c = n; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; table[n] = c; }
      let crcv = 0xffffffff; const buf = Buffer.concat([t, data]);
      for (let i = 0; i < buf.length; i++) crcv = table[(crcv ^ buf[i]) & 0xff] ^ (crcv >>> 8);
      crcv = (crcv ^ 0xffffffff) >>> 0; crc.writeUInt32BE(crcv);
      return Buffer.concat([len, buf, crc]);
    };
    const ihdr = Buffer.alloc(13); ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 6;
    const rows = [];
    for (let y = 0; y < h; y++) { rows.push(Buffer.from([0])); const px = Buffer.alloc(w * 4); for (let x = 0; x < w; x++) { px[x * 4] = 255; px[x * 4 + 1] = 0; px[x * 4 + 2] = 0; px[x * 4 + 3] = 255; } rows.push(px); }
    const idat = zlib.deflateSync(Buffer.concat(rows));
    return Buffer.concat([sig, chunk('IHDR', ihdr), chunk('IDAT', idat), chunk('IEND', Buffer.alloc(0))]);
  }
  const valid = makePng(8, 8);
  const pngPath = path.join(DIR, 'ext6-valid.png');
  fs.writeFileSync(pngPath, valid);
  const attSid = await newSession('ext6-attach');
  const pngUri = 'file:///' + pngPath.replace(/\\/g, '/');
  const r1 = await call('POST', `/api/session/${enc(attSid)}/prompt`, { text: 'VALID-PNG', files: [{ uri: pngUri }], delivery: 'steer' });
  out.sections.attachmentValidPng = { status: r1.status, bytes: valid.length, body: JSON.stringify(r1.json).slice(0, 400) };
  const r2 = await call('POST', `/api/session/${enc(attSid)}/prompt`, { text: 'DATA-PNG', files: [{ uri: 'data:image/png;base64,' + valid.toString('base64') }], delivery: 'steer' });
  out.sections.attachmentDataPng = { status: r2.status, body: JSON.stringify(r2.json).slice(0, 400) };
  const r3 = await call('POST', `/api/session/${enc(attSid)}/prompt`, { text: 'EMPTY-TEXT', files: [], delivery: 'steer' }, undefined);
  out.sections.promptEmptyText = { status: (await call('POST', `/api/session/${enc(attSid)}/prompt`, { text: '', delivery: 'steer' })).status };
  out.sections.promptWhitespaceOnly = await call('POST', `/api/session/${enc(attSid)}/prompt`, { text: '   ', delivery: 'steer' });
  out.sections.promptNoDeliveryField = await call('POST', `/api/session/${enc(attSid)}/prompt`, { text: 'NO-DELIVERY' });
  // duplicate id AFTER consumption
  const dupId = 'msg_' + Date.now().toString(16) + 'ext6after001';
  const a = await call('POST', `/api/session/${enc(attSid)}/prompt`, { id: dupId, text: 'AFTER-FIRST', delivery: 'steer' });
  await sleep(2000);
  const inList = await call('GET', `/api/session/${enc(attSid)}/message/${enc(dupId)}`);
  const b = await call('POST', `/api/session/${enc(attSid)}/prompt`, { id: dupId, text: 'AFTER-SECOND-DIFFERENT', delivery: 'steer' });
  const inList2 = await call('GET', `/api/session/${enc(attSid)}/message/${enc(dupId)}`);
  out.sections.duplicateIdAfterConsume = {
    firstStatus: a.status,
    presentAfterFirst: inList.status,
    secondStatus: b.status,
    secondBody: JSON.stringify(b.json).slice(0, 250),
    textAfterSecond: inList2.json && inList2.json.data ? ((inList2.json.data.payload && inList2.json.data.payload.text) || inList2.json.data.text) : inList2.status,
  };

  // ---------- D. location canonicalisation for reads ----------
  const variants2 = [
    { name: 'exact', dir: DIR },
    { name: 'trailing-backslash', dir: DIR + '\\' },
    { name: 'forward-slash', dir: DIR.replace(/\\/g, '/') },
    { name: 'lower-drive', dir: 'e:' + DIR.slice(1) },
    { name: 'upper-drive', dir: 'E:' + DIR.slice(1) },
  ];
  const locRes = [];
  for (const v of variants2) {
    const list = await call('GET', '/api/session?' + enc('location[directory]') + '=' + enc(v.dir));
    const forms = await call('GET', '/api/form?' + enc('location[directory]') + '=' + enc(v.dir));
    const models = await call('GET', '/api/model?' + enc('location[directory]') + '=' + enc(v.dir));
    locRes.push({ name: v.name, sessionStatus: list.status, sessionCount: list.json && list.json.data ? list.json.data.length : null, formStatus: forms.status, modelStatus: models.status, err: list.json && list.json._tag ? list.json.message : null });
  }
  out.sections.locationVariants = locRes;
  // directory= filter form
  const dirFilter = await call('GET', '/api/session?directory=' + enc(DIR));
  out.sections.directoryFilter = { status: dirFilter.status, count: dirFilter.json && dirFilter.json.data ? dirFilter.json.data.length : null };

  // ---------- E. auth: other username ----------
  out.sections.authOtherUser = await call('GET', '/api/session', undefined, 'Basic ' + Buffer.from(`admin:${reg.password}`, 'utf8').toString('base64'));
  out.sections.openapiNoAuth = await call('GET', '/openapi.json', undefined, null);
  out.sections.infoNoAuth = await call('GET', '/api/info', undefined, null);

  await call('DELETE', `/api/session/${enc(sid)}`);
  await call('DELETE', `/api/session/${enc(walkSid)}`);
  await call('DELETE', `/api/session/${enc(attSid)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('sections=' + Object.keys(out.sections).join(','));
})();
