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
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 60000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json, text: d.slice(0, 3000) }); });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'EXT-ATT-' + Date.now(), startedAt: new Date().toISOString(), steps: [], events: {} };

async function newSession(t) {
  const r = await call('POST', '/api/session', { title: t, location: { directory: DIR } });
  return r.json.data;
}
// last-user-message reader
async function lastUser(sid) {
  const r = await call('GET', `/api/session/${enc(sid)}/message?limit=3&order=desc`);
  const arr = Array.isArray(r.json && r.json.data) ? r.json.data : [];
  return arr.find((m) => m.type === 'user') || null;
}

(async () => {
  const sid = (await newSession('ext-attach')).id;
  out.session = { id: sid };

  // --- build fixture files
  const binPath = path.join(DIR, 'ext-binary.png');
  // real PNG header + IHDR + some bytes
  const png = Buffer.from('89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4' +
    '890000000a4944415478da63fcffff3f030005fe02fea4b2b02e0000000049454e44ae426082', 'hex');
  fs.writeFileSync(binPath, png);
  const cnPath = path.join(DIR, '中文 名 with spaces.txt');
  fs.writeFileSync(cnPath, 'EXT-CN-MARKER-1\n');
  const bigPath = path.join(DIR, 'ext-big.txt');
  fs.writeFileSync(bigPath, 'A'.repeat(4 * 1024 * 1024)); // 4 MiB
  const hugePath = path.join(DIR, 'ext-huge.txt');
  fs.writeFileSync(hugePath, 'B'.repeat(12 * 1024 * 1024)); // 12 MiB
  const lockedPath = path.join(DIR, 'ext-locked.txt');
  fs.writeFileSync(lockedPath, 'LOCKED-CONTENT\n');
  out.fixtures = { pngBytes: png.length, bigMiB: 4, hugeMiB: 12 };

  const toUri = (p) => 'file:///' + p.replace(/\\/g, '/').replace(/^([A-Za-z]:)/, '$1');
  const f2uri = (p) => 'file://' + p.replace(/\\/g, '/').replace(/ /g, '%20');

  async function att(name, uri, note) {
    const before = (await lastUser(sid)) ? (await lastUser(sid)).id : null;
    const r = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'ATT-' + name, files: [{ uri }], delivery: 'steer' });
    const rec = await lastUser(sid);
    let fileView = null;
    if (rec && rec.payload && Array.isArray(rec.payload.files)) {
      fileView = rec.payload.files.map((f) => ({
        mime: f.mime, hasData: !!f.data, dataLength: f.data ? f.data.length : 0,
        source: f.source ? { type: f.source.type, uri: f.source.uri, name: f.source.name } : null,
        keys: Object.keys(f),
      }));
    }
    out.steps.push({ name: 'att-' + name, note, uriSent: uri, status: r.status, error: r.json && r.json._tag ? r.json._tag + ':' + r.json.message : null, body: r.json ? JSON.stringify(r.json).slice(0, 300) : r.text, newMessageId: rec && before !== rec.id ? rec.id : null, files: fileView, ms: r.ms });
    return rec;
  }

  await att('png-standard', toUri(binPath), '真实 PNG 二进制，标准 file:/// 形式');
  await att('png-two-slash', 'file://' + binPath.replace(/\\/g, '/'), 'file:// + 盘符（两斜杠）形式');
  await att('png-localhost', 'file://localhost/' + binPath.replace(/\\/g, '/'), 'file://localhost 形式');
  await att('cn-name', f2uri(cnPath), '中文+空格文件名（空格已 percent 编码）');
  await att('cn-name-unencoded', 'file:///' + cnPath.replace(/\\/g, '/'), '中文+空格文件名（未编码）');
  await att('missing-file', toUri(path.join(DIR, 'does-not-exist.txt')), '文件不存在');
  await att('directory-as-uri', toUri(DIR), '把目录当附件');
  await att('unc-path', 'file:///%5C%5C127.0.0.1%5Cshare%5Cx.txt', 'UNC 路径形式');
  await att('data-uri', 'data:text/plain;base64,QUJD', 'data: URI');
  await att('http-uri', 'https://example.invalid/x.txt', 'http(s) URI');
  const bigRec = await att('big-4mib', toUri(bigPath), '4 MiB 文本附件');
  out.steps.push({ name: 'big-4mib-inline-size', inlined: bigRec && bigRec.payload && bigRec.payload.files ? bigRec.payload.files[0].data.length : null });
  await att('huge-12mib', toUri(hugePath), '12 MiB 文本附件（上限观察）');

  // empty files array / attachment-only message
  out.steps.push({ name: 'prompt-empty-files-array', result: await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'EMPTY-ARR', files: [], delivery: 'steer' }) });
  out.steps.push({ name: 'prompt-no-text', result: await call('POST', `/api/session/${enc(sid)}/prompt`, { files: [{ uri: toUri(binPath) }], delivery: 'steer' }) });

  // --- prompt idempotency by caller id, with DIFFERENT text
  const fixedId = 'msg_' + Date.now().toString(16) + 'extdup0001';
  const d1 = await call('POST', `/api/session/${enc(sid)}/prompt`, { id: fixedId, text: 'DUP-FIRST-TEXT', delivery: 'steer' });
  const d2 = await call('POST', `/api/session/${enc(sid)}/prompt`, { id: fixedId, text: 'DUP-SECOND-DIFFERENT', delivery: 'steer' });
  const msgs = await call('GET', `/api/session/${enc(sid)}/message?limit=80&order=asc`);
  const arr = Array.isArray(msgs.json && msgs.json.data) ? msgs.json.data : [];
  const withId = arr.filter((m) => m.id === fixedId);
  out.steps.push({
    name: 'prompt-duplicate-id-different-text',
    first: { status: d1.status, body: JSON.stringify(d1.json).slice(0, 200) },
    second: { status: d2.status, body: JSON.stringify(d2.json).slice(0, 200) },
    recordsWithId: withId.length,
    texts: withId.map((m) => (m.payload && m.payload.text) || m.text),
    inboxAfter: (await call('GET', `/api/session/${enc(sid)}/inbox`)).json,
  });

  // --- SSE: types filter + taxonomy + Last-Event-ID
  out.events.taxonomy = await new Promise((resolve) => {
    const seen = {};
    const samples = {};
    const req = http.request({ host, port, path: '/api/event', method: 'GET', headers: { authorization: auth, accept: 'text/event-stream' }, timeout: 30000 }, (res) => {
      let buf = '';
      const t0 = Date.now();
      res.on('data', (chunk) => {
        buf += chunk.toString('utf8');
        let idx;
        while ((idx = buf.indexOf('\n\n')) >= 0) {
          const raw = buf.slice(0, idx); buf = buf.slice(idx + 2);
          const ev = {};
          for (const line of raw.split('\n')) {
            if (line.startsWith('event:')) ev.event = line.slice(6).trim();
            else if (line.startsWith('data:')) ev.data = line.slice(5).trim();
            else if (line.startsWith('id:')) ev.id = line.slice(3).trim();
            else if (line.startsWith('retry:')) ev.retry = line.slice(6).trim();
          }
          if (ev.event) { seen[ev.event] = (seen[ev.event] || 0) + 1; if (!samples[ev.event]) samples[ev.event] = String(ev.data).slice(0, 500); if (ev.id && !samples['_id:' + ev.event]) samples['_id:' + ev.event] = ev.id; }
        }
      });
      // generate activity while streaming
      (async () => {
        await sleep(600);
        await call('POST', `/api/session/${enc(sid)}/form`, { title: 'sse-form', fields: [{ key: 'q0', type: 'string', required: true }] });
        const fl = await call('GET', `/api/session/${enc(sid)}/form`);
        const fid = fl.json.data[0] && fl.json.data[0].id;
        await call('POST', `/api/session/${enc(sid)}/form/${enc(fid)}/reply`, { answer: { q0: 'sse' } });
        await call('POST', '/api/session/' + enc(sid) + '/permission', { action: 'shell', resources: ['cat sse.txt'] });
        const pl = await call('GET', `/api/session/${enc(sid)}/permission`);
        if (Array.isArray(pl.json && pl.json.data) && pl.json.data.length) await call('POST', `/api/session/${enc(sid)}/permission/${enc(pl.json.data[0].id)}/reply`, { decision: 'reject' });
        await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'sse-synthetic' });
        await sleep(2500);
        req.destroy();
        resolve({ counts: seen, sampleData: samples, closedAt: new Date().toISOString(), heldMs: Date.now() - t0 });
      })();
    });
    req.on('error', (e) => resolve({ error: String(e), counts: seen }));
    req.end();
  });

  // types filter
  out.events.typesFilter = await new Promise((resolve) => {
    const seen = {};
    const req = http.request({ host, port, path: '/api/event?types=' + enc('session.idle') + '&types=' + enc('form.updated'), method: 'GET', headers: { authorization: auth, accept: 'text/event-stream' }, timeout: 20000 }, (res) => {
      let buf = '';
      res.on('data', (c) => {
        buf += c.toString('utf8');
        let idx;
        while ((idx = buf.indexOf('\n\n')) >= 0) { const raw = buf.slice(0, idx); buf = buf.slice(idx + 2);
          for (const line of raw.split('\n')) if (line.startsWith('event:')) { const t = line.slice(6).trim(); seen[t] = (seen[t] || 0) + 1; } }
      });
      res.on('end', () => resolve({ status: res.statusCode, contentType: res.headers['content-type'], counts: seen }));
      (async () => { await sleep(500); await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'typed-filter', resume: true }); await sleep(2500); req.destroy(); })();
    });
    req.on('error', (e) => resolve({ error: String(e), counts: seen }));
    req.end();
  });

  // Last-Event-ID
  const lastId = out.events.taxonomy && out.events.taxonomy.sampleData ? Object.values(out.events.taxonomy.sampleData).find((v) => typeof v === 'string' && /^evt_|^[0-9]+$/.test(v)) : null;
  out.events.lastEventIdProbe = await new Promise((resolve) => {
    const first = [];
    const req = http.request({ host, port, path: '/api/event', method: 'GET', headers: { authorization: auth, accept: 'text/event-stream', 'last-event-id': String(lastId || 'evt_nonexistent_1') }, timeout: 12000 }, (res) => {
      let buf = '';
      res.on('data', (c) => { buf += c.toString('utf8'); let idx; while ((idx = buf.indexOf('\n\n')) >= 0) { const raw = buf.slice(0, idx); buf = buf.slice(idx + 2); const e = {}; for (const line of raw.split('\n')) { if (line.startsWith('event:')) e.event = line.slice(6).trim(); if (line.startsWith('id:')) e.id = line.slice(3).trim(); if (line.startsWith('data:')) e.data = line.slice(5).trim().slice(0, 200); } first.push(e); } });
      (async () => { await sleep(3000); req.destroy(); resolve({ sentLastEventId: String(lastId || 'evt_nonexistent_1'), receivedCount: first.length, firstThree: first.slice(0, 3), replayedOlderEvents: first.filter((x) => x.event && x.event !== 'server.connected').length }); })();
    });
    req.on('error', (e) => resolve({ error: String(e), receivedCount: first.length }));
    req.end();
  });

  // --- pagination with concurrent writes
  const s2 = await newSession('ext-pagination');
  const pid2 = s2.id;
  const seed = [];
  for (let i = 0; i < 6; i++) {
    const r = await call('POST', `/api/session/${enc(pid2)}/prompt`, { text: 'SEED-' + i, delivery: 'queue' });
    seed.push(r.status);
  }
  out.pagination = { seeded: seed };
  const pages = [];
  let cursor = null;
  for (let pageNo = 0; pageNo < 8; pageNo++) {
    const qs = cursor ? `limit=2&cursor=${enc(cursor)}` : 'limit=2&order=asc';
    const pg = await call('GET', `/api/session/${enc(pid2)}/message?${qs}`);
    const data = Array.isArray(pg.json && pg.json.data) ? pg.json.data : [];
    pages.push({ pageNo, status: pg.status, ids: data.map((m) => m.id), hasMore: pg.json ? pg.json.hasMore : null, nextCursor: pg.json && pg.json.cursor ? String(pg.json.cursor).slice(0, 40) : (pg.json ? pg.json.nextCursor : null), keys: pg.json ? Object.keys(pg.json) : null });
    // concurrent write in the middle of paging
    await call('POST', `/api/session/${enc(pid2)}/prompt`, { text: 'CONCURRENT-' + pageNo, delivery: 'queue' });
    if (!pg.json || !pg.json.cursor) break;
    cursor = pg.json.cursor;
    if (pageNo > 5) break;
  }
  out.pagination.pages = pages;
  const all = await call('GET', `/api/session/${enc(pid2)}/message?limit=100&order=asc`);
  const allArr = Array.isArray(all.json && all.json.data) ? all.json.data : [];
  out.pagination.totalNow = allArr.length;
  const seenIds = pages.flatMap((p) => p.ids);
  out.pagination.duplicates = seenIds.length - new Set(seenIds).size;
  out.pagination.missingFromPages = allArr.filter((m) => !seenIds.includes(m.id)).map((m) => ({ id: m.id, type: m.type }));

  await call('DELETE', `/api/session/${enc(sid)}`);
  await call('DELETE', `/api/session/${enc(pid2)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('steps=' + out.steps.length + ' events=' + JSON.stringify(Object.keys(out.events)));
})();
