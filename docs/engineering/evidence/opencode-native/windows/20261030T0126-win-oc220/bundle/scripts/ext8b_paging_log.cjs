const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const DIR = path.join(root, 'project');

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 40000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json: j, text: d.slice(0, 800), bytes: Buffer.byteLength(d) }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const dec = (t) => { try { return JSON.parse(Buffer.from(t, 'base64').toString('utf8')); } catch { return null; } };
const out = { runId: 'EXT8B-' + Date.now(), startedAt: new Date().toISOString() };

async function walk(name, startQs, pick, maxPages) {
  const sid = out.session;
  const pages = [];
  const seen = new Set();
  let qs = startQs;
  let prevQs = null;
  for (let i = 0; i < maxPages; i++) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?${qs}`);
    if (r.status !== 200) { pages.push({ page: i, qs: qs.slice(0, 120), status: r.status, error: String(r.text).slice(0, 130) }); break; }
    const ids = r.json.data.map((m) => m.id);
    ids.forEach((x) => seen.add(x));
    const token = r.json.cursor ? r.json.cursor[pick.name] : null;
    pages.push({ page: i, count: ids.length, first: ids[0], last: ids[ids.length - 1], tokenDecoded: token ? dec(token) : null });
    if (!token) { pages.push({ note: 'stop: no token' }); break; }
    const nq = `limit=${pick.limit || 3}&cursor[${pick.name}]=${token}`;
    if (nq === prevQs) { pages.push({ note: 'stop: repeated request' }); break; }
    prevQs = qs;
    qs = nq;
  }
  return { name, pages, unique: seen.size };
}

(async () => {
  const s = await call('POST', '/api/session', { title: 'ext8b-big-history', location: { directory: DIR } });
  const sid = s.json.data.id;
  out.session = sid;

  // build history cheaply with agent switches (each writes a message, no model turn)
  let switched = 0;
  for (let i = 0; i < 260; i++) {
    const r = await call('POST', `/api/session/${enc(sid)}/agent`, { agent: i % 2 ? 'plan' : 'build' });
    if (r.status === 204) switched++;
  }
  out.agentSwitches = switched;
  const asc200 = await call('GET', `/api/session/${enc(sid)}/message?limit=200&order=asc`);
  const desc200 = await call('GET', `/api/session/${enc(sid)}/message?limit=200&order=desc`);
  out.caps = {
    asc200: { status: asc200.status, count: asc200.json.data.length, bytes: asc200.bytes, cursor: asc200.json.cursor },
    desc200: { status: desc200.status, count: desc200.json.data.length, cursor: desc200.json.cursor },
    limit201: (await call('GET', `/api/session/${enc(sid)}/message?limit=201&order=asc`)).status,
  };

  const walks = [];
  walks.push(await walk('G-desc-previous', 'limit=3&order=desc', { name: 'previous', limit: 3 }, 100));
  walks.push(await walk('H-desc-next', 'limit=3&order=desc', { name: 'next', limit: 3 }, 100));
  walks.push(await walk('I-asc-next', 'limit=3&order=asc', { name: 'next', limit: 3 }, 100));
  walks.push(await walk('J-asc-previous', 'limit=3&order=asc', { name: 'previous', limit: 3 }, 100));
  out.walks = walks.map((w) => ({ name: w.name, unique: w.unique, pages: w.pages.length, lastPages: w.pages.slice(-2) }));

  // larger page size to reduce requests: does limit=200 paging advance at all?
  const big = [];
  let qs = 'limit=200&order=desc';
  for (let i = 0; i < 4; i++) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?${qs}`);
    if (r.status !== 200) { big.push({ page: i, status: r.status }); break; }
    big.push({ page: i, count: r.json.data.length, first: r.json.data[0].id, last: r.json.data[r.json.data.length - 1].id, hasPrev: !!(r.json.cursor && r.json.cursor.previous) });
    if (!r.json.cursor || !r.json.cursor.previous) break;
    qs = `limit=200&cursor[previous]=${r.json.cursor.previous}`;
  }
  out.bigPaging = big;

  // the experimental log endpoint as an alternative full-history read
  const log = await call('GET', `/api/experimental/session/${enc(sid)}/log`);
  out.experimentalLog = { status: log.status, bytes: log.bytes, keys: log.json ? Object.keys(log.json) : null, count: log.json && Array.isArray(log.json.data) ? log.json.data.length : null, sample: String(JSON.stringify(log.json)).slice(0, 500) };
  const logLimited = await call('GET', `/api/experimental/session/${enc(sid)}/log?limit=200`);
  out.experimentalLogLimited = { status: logLimited.status, count: logLimited.json && Array.isArray(logLimited.json.data) ? logLimited.json.data.length : null };

  // terminal read as a screen-fallback channel (does it see the TUI?)
  const termList = await call('GET', `/api/experimental/session/${enc(sid)}/terminal`);
  out.terminalList = { status: termList.status, body: String(JSON.stringify(termList.json)).slice(0, 300) };
  const termRead = await call('GET', `/api/experimental/session/${enc(sid)}/terminal/read?lines=30`);
  out.terminalRead = { status: termRead.status, body: String(JSON.stringify(termRead.json)).slice(0, 300) };

  await call('DELETE', `/api/session/${enc(sid)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('switches=' + switched + ' asc200=' + out.caps.asc200.count + ' walks=' + JSON.stringify(out.walks.map((w) => w.name + ':' + w.unique)) + ' log=' + JSON.stringify(out.experimentalLog.count));
})();
