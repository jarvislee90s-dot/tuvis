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
    const started = Date.now();
    const rawBody = bodyArg === undefined ? undefined : (typeof bodyArg === 'string' ? bodyArg : JSON.stringify(bodyArg));
    const headers = { authorization: auth, accept: 'application/json' };
    if (rawBody !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(rawBody); }
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 30000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, json: j, text: d.slice(0, 400) }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    if (rawBody !== undefined) r.write(rawBody);
    r.end();
  });
}
const enc = encodeURIComponent;
const dec = (t) => { try { return JSON.parse(Buffer.from(t, 'base64').toString('utf8')); } catch { return null; } };
const out = { runId: 'EXT8C-' + Date.now(), startedAt: new Date().toISOString() };

(async () => {
  const s = await call('POST', '/api/session', '{"title":"ext8c"}');
  const sid = s.json.data.id;
  out.session = sid;
  // 20 cheap messages via agent switches
  for (let i = 0; i < 20; i++) await call('POST', `/api/session/${enc(sid)}/agent`, { agent: i % 2 ? 'plan' : 'build' });
  const full = await call('GET', `/api/session/${enc(sid)}/message?limit=100&order=asc`);
  const all = full.json.data.map((m) => m.id);
  out.total = all.length;

  async function scalarWalk(label, startQs, pick, maxPages) {
    const pages = [];
    const seen = new Set();
    let token = null;
    for (let i = 0; i < maxPages; i++) {
      const qs = i === 0 ? startQs : `limit=3&cursor=${token}`;
      const r = await call('GET', `/api/session/${enc(sid)}/message?${qs}`);
      if (r.status !== 200) { pages.push({ page: i, qs: String(qs).slice(0, 90), status: r.status, error: String(r.text).slice(0, 120) }); break; }
      const ids = r.json.data.map((m) => m.id);
      ids.forEach((x) => seen.add(x));
      token = r.json.cursor ? r.json.cursor[pick] : null;
      pages.push({ page: i, count: ids.length, first: ids[0], last: ids[ids.length - 1], tokenKind: pick, decoded: token ? dec(token) : null });
      if (!token) { pages.push({ note: 'stop: no token' }); break; }
    }
    return { label, pick, pages, unique: seen.size, coverage: all.filter((x) => seen.has(x)).length };
  }

  const walks = [];
  walks.push(await scalarWalk('scalar-next-from-asc', 'limit=3&order=asc', 'next', 10));
  walks.push(await scalarWalk('scalar-previous-from-desc', 'limit=3&order=desc', 'previous', 10));
  walks.push(await scalarWalk('scalar-next-from-desc', 'limit=3&order=desc', 'next', 10));
  walks.push(await scalarWalk('scalar-previous-from-asc', 'limit=3&order=asc', 'previous', 10));
  out.scalarWalks = walks.map((w) => ({ label: w.label, unique: w.unique, coverage: w.coverage, of: out.total, tail: w.pages.slice(-2) }));

  // does the scalar cursor + explicit order work, and does order=asc+next differ?
  const combo = [];
  const first = await call('GET', `/api/session/${enc(sid)}/message?limit=3&order=asc`);
  for (const [name, qs] of [
    ['cursor+order=asc', `limit=3&order=asc&cursor=${first.json.cursor.next}`],
    ['cursor+order=desc', `limit=3&order=desc&cursor=${first.json.cursor.next}`],
    ['cursor only', `limit=3&cursor=${first.json.cursor.next}`],
    ['cursor=previous token', `limit=3&cursor=${first.json.cursor.previous}`],
    ['cursor with both keys', `limit=3&cursor[next]=${first.json.cursor.next}&cursor[previous]=${first.json.cursor.previous}`],
  ]) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?${qs}`);
    combo.push({ name, status: r.status, ids: r.json && r.json.data ? r.json.data.map((m) => m.id) : null, error: r.json && r.json._tag ? r.json._tag + ':' + r.json.message : null });
  }
  out.combos = combo;

  await call('DELETE', `/api/session/${enc(sid)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('total=' + out.total + ' walks=' + JSON.stringify(out.scalarWalks.map((w) => w.label + ':' + w.unique + '/' + w.coverage)));
})();
