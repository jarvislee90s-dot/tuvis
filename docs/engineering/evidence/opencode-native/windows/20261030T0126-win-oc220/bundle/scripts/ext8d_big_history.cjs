const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');

function call(method, reqPath, bodyArg) {
  return new Promise((resolve) => {
    const rawBody = bodyArg === undefined ? undefined : (typeof bodyArg === 'string' ? bodyArg : JSON.stringify(bodyArg));
    const headers = { authorization: auth, accept: 'application/json' };
    if (rawBody !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(rawBody); }
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 40000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, json: j, text: d.slice(0, 300), bytes: Buffer.byteLength(d) }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    if (rawBody !== undefined) r.write(rawBody);
    r.end();
  });
}
const enc = encodeURIComponent;
const out = { runId: 'EXT8D-' + Date.now(), startedAt: new Date().toISOString() };

(async () => {
  const s = await call('POST', '/api/session', { title: 'ext8d-big' });
  const sid = s.json.data.id;
  out.session = sid;
  let n = 0;
  for (let i = 0; i < 260; i++) { const r = await call('POST', `/api/session/${enc(sid)}/agent`, { agent: i % 2 ? 'plan' : 'build' }); if (r.status === 204) n++; }
  out.messagesExpected = n;

  // ground truth via scalar walk (limit=200 -> two pages should be enough)
  const pages = [];
  const seen = new Set();
  let qs = 'limit=200&order=asc';
  for (let i = 0; i < 12; i++) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?${qs}`);
    if (r.status !== 200) { pages.push({ page: i, qs: qs.slice(0, 110), status: r.status, error: String(r.text).slice(0, 130) }); break; }
    const ids = r.json.data.map((m) => m.id);
    ids.forEach((x) => seen.add(x));
    pages.push({ page: i, isCursorRequest: qs.startsWith('limit=200&cursor='), count: ids.length, first: ids[0], last: ids[ids.length - 1], token: r.json.cursor ? 'yes' : 'no', bytes: r.bytes });
    const t = r.json.cursor && r.json.cursor.next;
    if (!t) { pages.push({ note: 'stop: no next token' }); break; }
    qs = `limit=200&cursor=${t}`;
  }
  out.scalarWalk = { pages, unique: seen.size, coverageRatio: seen.size + '/' + n };

  // small pages, many steps
  const pages5 = [];
  const seen5 = new Set();
  let qs5 = 'limit=5&order=asc';
  for (let i = 0; i < 80; i++) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?${qs5}`);
    if (r.status !== 200) { pages5.push({ page: i, status: r.status, error: String(r.text).slice(0, 120) }); break; }
    const ids = r.json.data.map((m) => m.id);
    ids.forEach((x) => seen5.add(x));
    if (i < 3 || i > 50) pages5.push({ page: i, count: ids.length, first: ids[0] });
    const t = r.json.cursor && r.json.cursor.next;
    if (!t || ids.length === 0) { pages5.push({ page: i, note: 'stop', count: ids.length }); break; }
    qs5 = `limit=5&cursor=${t}`;
  }
  out.smallWalk = { steps: pages5.length, unique: seen5.size, coverageRatio: seen5.size + '/' + n, sample: pages5.slice(0, 6) };

  // interleaved write during the walk: does the cursor survive a new message?
  const p6 = [];
  const seen6 = new Set();
  let qs6 = 'limit=5&order=asc';
  for (let i = 0; i < 70; i++) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?${qs6}`);
    if (r.status !== 200) break;
    const ids = r.json.data.map((m) => m.id);
    ids.forEach((x) => seen6.add(x));
    p6.push({ page: i, count: ids.length });
    if (i === 2) await call('POST', `/api/session/${enc(sid)}/agent`, { agent: 'general' });
    const t = r.json.cursor && r.json.cursor.next;
    if (!t || !ids.length) break;
    qs6 = `limit=5&cursor=${t}`;
  }
  out.writeDuringWalk = { pages: p6.length, unique: seen6.size, expectedAfterWrite: n + 1 };

  await call('DELETE', `/api/session/${enc(sid)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('expected=' + n + ' scalar=' + out.scalarWalk.unique + ' small=' + out.smallWalk.unique + ' duringWrite=' + out.writeDuringWalk.unique);
})();
