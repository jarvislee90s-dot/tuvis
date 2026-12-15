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
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 20000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json, body: d.split(reg.password).join('<REDACTED>').slice(0, 4000) }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const qloc = (dir) => encodeURIComponent('location[directory]') + '=' + enc(dir);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'EXT-PERM-' + Date.now(), startedAt: new Date().toISOString(), steps: [], files: {} };

const ACTION = 'shell';
const RES = 'cat ext-probe-marker.txt';
const SAVE = ['cat ext-probe-marker.txt'];

async function session(title, perms) {
  const body = { title, location: { directory: DIR } };
  if (perms) body.permissions = perms;
  const r = await call('POST', '/api/session', body);
  return r.json && r.json.data ? r.json.data : null;
}
async function createPerm(sid, extra) {
  const body = Object.assign({ action: ACTION, resources: [RES], save: SAVE }, extra || {});
  return call('POST', `/api/session/${enc(sid)}/permission`, body);
}
async function pending(sid) {
  const r = await call('GET', `/api/session/${enc(sid)}/permission?` + qloc(DIR));
  return r.json && r.json.data ? r.json.data : { readStatus: r.status };
}
async function reply(sid, rid, decision) {
  return call('POST', `/api/session/${enc(sid)}/permission/${enc(rid)}/reply`, { decision });
}
async function saved(projectID) {
  const r = await call('GET', '/api/permission/saved' + (projectID ? '?projectID=' + enc(projectID) : ''));
  return { status: r.status, data: r.json && r.json.data ? r.json.data : r.json };
}
function snapTree() {
  const found = [];
  const walk = (d, depth) => {
    if (depth > 4) return;
    let ents; try { ents = fs.readdirSync(d, { withFileTypes: true }); } catch { return; }
    for (const e of ents) {
      const full = path.join(d, e.name);
      if (e.isDirectory()) walk(full, depth + 1);
      else if (/permission/i.test(e.name)) found.push(full);
    }
  };
  walk(root, 0);
  return found;
}

(async () => {
  // 1) session with ask rule for shell
  const s = await session('ext-perm-ask', [{ action: ACTION, resource: '*', effect: 'ask' }]);
  out.session = s ? { id: s.id, projectID: s.projectID, permissions: s.permissions, location: s.location } : { createFailed: true };
  if (!s) { fs.writeFileSync(outFile, JSON.stringify(out, null, 2)); return; }
  const sid = s.id, pid = s.projectID;

  // baseline saved list
  out.steps.push({ name: 'saved-before', note: '设置前该 project 的持久规则', result: await saved(pid) });
  out.files.before = snapTree();

  // 2) create a pending request directly (no model)
  const c1 = await createPerm(sid);
  out.steps.push({ name: 'create-permission-ask', status: c1.status, body: c1.json, ms: c1.ms });
  const list1 = await pending(sid);
  out.steps.push({ name: 'pending-after-create', result: list1 });

  // 2b) same without save/source shape variants
  const c2 = await createPerm('ses_nonexistent_zzz');
  out.steps.push({ name: 'create-on-unknown-session', status: c2.status, body: c2.json });

  if (!Array.isArray(list1) || list1.length === 0) {
    out.fatal = 'no pending request created';
    fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
    return;
  }
  const rid = list1[0].id;

  // 3) detail read + global request list scoping
  out.steps.push({ name: 'detail', result: (await call('GET', `/api/session/${enc(sid)}/permission/${enc(rid)}`)).json });
  const g1 = await call('GET', '/api/permission/request');
  const g2 = await call('GET', '/api/permission/request?' + qloc(DIR));
  out.steps.push({
    name: 'global-scope',
    note: '不带 location 与带 location 的全局 pending 对比',
    withoutLocation: { status: g1.status, count: g1.json && g1.json.data ? g1.json.data.length : null },
    withLocation: { status: g2.status, count: g2.json && g2.json.data ? g2.json.data.length : null },
  });

  // 4) reply 'always'
  const rAlways = await reply(sid, rid, 'always');
  out.steps.push({ name: 'reply-always', status: rAlways.status, body: rAlways.json, ms: rAlways.ms });
  out.steps.push({ name: 'pending-after-always', result: await pending(sid) });
  const savedAfter = await saved(pid);
  out.steps.push({ name: 'saved-after-always', result: savedAfter });
  out.files.after = snapTree();
  const rule = savedAfter.data && savedAfter.data.length ? savedAfter.data[0] : null;
  out.savedRuleShape = rule;

  // 4b) invalid decision value
  const c3 = await createPerm(sid);
  const list3 = await pending(sid);
  if (Array.isArray(list3) && list3.length) {
    const bad = await reply(sid, list3[0].id, 'sometimes');
    out.steps.push({ name: 'reply-invalid-decision', status: bad.status, body: bad.json });
  }

  // 4c) double reply on the settled first request
  const dbl = await reply(sid, rid, 'once');
  out.steps.push({ name: 'reply-twice-same-request', status: dbl.status, body: dbl.json });

  // 5) does the saved rule now auto-allow?
  const c4 = await createPerm(sid);
  const list4 = await pending(sid);
  out.steps.push({ name: 'create-after-saved-rule', createBody: c4.json, pendingCount: Array.isArray(list4) ? list4.length : list4 });

  // 5b) also test the other session-scoped rule shape: resource 'cat *' wildcard coverage
  const s2 = await session('ext-perm-scope', [{ action: ACTION, resource: '*', effect: 'ask' }]);
  if (s2) {
    const cb = await call('POST', `/api/session/${enc(s2.id)}/permission`, { action: ACTION, resources: ['cat OTHER-file.txt'], save: ['cat OTHER-file.txt'] });
    const pb = await call('GET', `/api/session/${enc(s2.id)}/permission?` + qloc(DIR));
    out.steps.push({ name: 'other-resource-not-covered', create: cb.json, pending: Array.isArray(pb) ? pb : pb.result });
    if (Array.isArray(pb) && pb.length) {
      const rr = await reply(s2.id, pb[0].id, 'once');
      out.steps.push({ name: 'reply-once', status: rr.status });
      out.steps.push({ name: 'saved-after-once', result: await saved(s2.projectID || pid) });
    }
    out.steps.push({ name: 'delete-session-s2', status: (await call('DELETE', `/api/session/${enc(s2.id)}`)).status });
  }

  // 6) PATCH saved rule, then DELETE to restore
  if (rule) {
    const p = await call('PATCH', `/api/permission/saved/${enc(String(rule.id))}`, { resource: 'cat RENAMED.txt' });
    out.steps.push({ name: 'saved-patch', status: p.status, body: p.json });
    out.steps.push({ name: 'saved-list-after-patch', result: await saved(pid) });
    const d = await call('DELETE', `/api/permission/saved/${enc(String(rule.id))}`);
    out.steps.push({ name: 'saved-delete', status: d.status, body: d.json });
    out.steps.push({ name: 'saved-list-after-delete', result: await saved(pid) });
    // and check ask returns
    const c5 = await createPerm(sid);
    const list5 = await pending(sid);
    out.steps.push({ name: 'create-after-delete', create: c5.json, pendingCount: Array.isArray(list5) ? list5.length : list5 });
    if (Array.isArray(list5) && list5.length) out.steps.push({ name: 'reply-reject', status: (await reply(sid, list5[0].id, 'reject')).status });
  }
  out.files.afterCleanup = snapTree();
  out.steps.push({ name: 'final-saved-list', result: await saved(pid) });
  out.steps.push({ name: 'delete-session', status: (await call('DELETE', `/api/session/${enc(sid)}`)).status });

  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('steps=' + out.steps.length + ' session=' + sid);
})();
