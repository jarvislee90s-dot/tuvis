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

function call(method, reqPath, body, authHeader) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { accept: 'application/json' };
    if (authHeader !== null) headers.authorization = authHeader || auth;
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 25000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json, text: d.slice(0, 1200), wwwAuth: res.headers['www-authenticate'] || null, ct: res.headers['content-type'] }); });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const qloc = (dir) => encodeURIComponent('location[directory]') + '=' + enc(dir);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'EXT-MISC-' + Date.now(), startedAt: new Date().toISOString(), steps: {} };

(async () => {
  // 1) discovery-ish reads that the adapter needs
  out.steps.info = await call('GET', '/api/info');
  out.steps.config = await call('GET', '/api/config');
  out.steps.configShell = await call('GET', '/api/config/shell');
  out.steps.providers = await call('GET', '/api/provider');
  out.steps.models = await call('GET', '/api/model?' + qloc(DIR));
  out.steps.modelsDefault = await call('GET', '/api/model/default?' + qloc(DIR));
  out.steps.agents = await call('GET', '/api/agent');
  out.steps.projects = await call('GET', '/api/project');
  out.steps.locations = await call('GET', '/api/location');
  out.steps.sessionStats = await call('GET', '/api/experimental/session/stats');

  // 2) auth matrix on this generation (no credential rotation assumed)
  out.steps.authMatrix = {
    none: await call('GET', '/api/session', undefined, null),
    bearer: await call('GET', '/api/session', undefined, 'Bearer whatever'),
    wrongBasic: await call('GET', '/api/session', undefined, 'Basic ' + Buffer.from('opencode:wrongpassword', 'utf8').toString('base64')),
    otherUser: await call('GET', '/api/session', undefined, 'Basic ' + Buffer.from('admin:' + (reg.password || ''), 'utf8').toString('base64')),
  };
  out.steps.wwwAuthenticate = out.steps.authMatrix.none.wwwAuth;

  // 3) openapi + version pinning
  const oa = await call('GET', '/openapi.json');
  out.steps.openapi = { status: oa.status, paths: oa.json ? Object.keys(oa.json.paths).length : null, version: oa.json && oa.json.info ? oa.json.info.version : null, title: oa.json && oa.json.info ? oa.json.info.title : null };

  // 4) agent switch effects and readback (no model turn needed)
  const sres = await call('POST', '/api/session', { title: 'ext-misc', location: { directory: DIR } });
  const sid = sres.json.data.id;
  out.session = { id: sid };
  const before = await call('GET', `/api/session/${enc(sid)}`);
  const agents = out.steps.agents.json && out.steps.agents.json.data ? out.steps.agents.json.data : [];
  out.steps.agentList = agents.map((a) => ({ id: a.id, mode: a.mode, hidden: a.hidden, hasModel: !!a.model, permissions: (a.permissions || []).length }));
  const primary = agents.filter((a) => a.mode === 'primary' || a.mode === 'all').map((a) => a.id);
  for (const a of primary.slice(0, 4)) {
    const sw = await call('POST', `/api/session/${enc(sid)}/agent`, { agent: a });
    const after = await call('GET', `/api/session/${enc(sid)}`);
    out.steps['switchAgent-' + a] = { status: sw.status, sessionAgent: after.json.data ? after.json.data.agent : null, ms: sw.ms };
  }
  const badAgent = await call('POST', `/api/session/${enc(sid)}/agent`, { agent: 'no-such-agent-xyz' });
  out.steps.switchAgentUnknown = { status: badAgent.status, body: badAgent.json };
  const subAgent = agents.find((a) => a.mode === 'subagent');
  if (subAgent) out.steps.switchAgentSubagent = { id: subAgent.id, result: await call('POST', `/api/session/${enc(sid)}/agent`, { agent: subAgent.id }) };

  // 5) model switch effects + readback + unknown model
  const models = out.steps.models.json && out.steps.models.json.data ? out.steps.models.json.data : [];
  out.steps.modelCount = models.length;
  out.steps.modelSample = models.slice(0, 6).map((m) => ({ id: m.id || m.modelID, providerID: m.providerID, hasCost: !!m.cost, limit: m.limit }));
  if (models.length) {
    const m = models[0];
    const ref = { id: m.id || m.modelID, providerID: m.providerID };
    const sw = await call('POST', `/api/session/${enc(sid)}/model`, { model: ref });
    const after = await call('GET', `/api/session/${enc(sid)}`);
    out.steps.switchModel = { ref, status: sw.status, sessionModel: after.json.data ? after.json.data.model : null, messageTypes: null };
    const msgs = await call('GET', `/api/session/${enc(sid)}/message?limit=20&order=asc`);
    out.steps.switchModel.messageTypes = Array.isArray(msgs.json && msgs.json.data) ? msgs.json.data.map((x) => x.type) : [];
  }
  out.steps.switchModelUnknown = await call('POST', `/api/session/${enc(sid)}/model`, { model: { id: 'no-such-model', providerID: 'no-such-provider' } });

  // 6) PATCH session: permissions / title / time
  const p1 = await call('PATCH', `/api/session/${enc(sid)}`, { permissions: [{ action: 'shell', resource: '*', effect: 'deny' }] });
  const a1 = await call('GET', `/api/session/${enc(sid)}`);
  out.steps.patchPermissionsDeny = { status: p1.status, permissionsNow: a1.json.data ? a1.json.data.permissions : null };
  const permCreate = await call('POST', `/api/session/${enc(sid)}/permission`, { action: 'shell', resources: ['cat x'] });
  out.steps.patchDenyReallyBlocks = { create: permCreate.json };
  const p2 = await call('PATCH', `/api/session/${enc(sid)}`, { title: 'renamed-by-ext5' });
  out.steps.patchTitle = { status: p2.status, titleNow: (await call('GET', `/api/session/${enc(sid)}`)).json.data.title };
  const p3 = await call('PATCH', `/api/session/${enc(sid)}`, { time: { archived: Date.now() } });
  out.steps.patchArchived = { status: p3.status, body: p3.json };
  const listAfterArchive = await call('GET', '/api/session?' + qloc(DIR));
  out.steps.sessionListAfterArchive = { status: listAfterArchive.status, count: Array.isArray(listAfterArchive.json && listAfterArchive.json.data) ? listAfterArchive.json.data.length : null, ids: Array.isArray(listAfterArchive.json && listAfterArchive.json.data) ? listAfterArchive.json.data.map((x) => x.id).slice(0, 5) : null };

  // 7) fork + children
  const fk = await call('POST', `/api/session/${enc(sid)}/fork`, {});
  out.steps.fork = { status: fk.status, body: JSON.stringify(fk.json).slice(0, 300) };
  if (fk.json && fk.json.data) {
    const fid = fk.json.data.id;
    out.steps.forkMessages = (await call('GET', `/api/session/${enc(fid)}/message?limit=20&order=asc`)).json.data.map((m) => m.type);
    await call('DELETE', `/api/session/${enc(fid)}`);
  }

  // 8) message detail endpoint + unknown message id
  const msgs = await call('GET', `/api/session/${enc(sid)}/message?limit=5&order=asc`);
  if (Array.isArray(msgs.json && msgs.json.data) && msgs.json.data.length) {
    const mid = msgs.json.data[0].id;
    out.steps.messageDetail = { status: (await call('GET', `/api/session/${enc(sid)}/message/${enc(mid)}`)).status };
  }
  out.steps.messageDetailUnknown = await call('GET', `/api/session/${enc(sid)}/message/msg_00000000000000000000000000`);

  // 9) duplicate session id creation / POST session shapes
  out.steps.postSessionNoLocation = await call('POST', '/api/session', { title: 'no-location' });
  out.steps.postSessionRelativeDir = await call('POST', '/api/session', { title: 'rel', location: { directory: 'project' } });
  out.steps.postSessionTrailingSlash = await call('POST', '/api/session', { title: 'slash', location: { directory: DIR + '\\' } });
  out.steps.postSessionForwardSlash = await call('POST', '/api/session', { title: 'fwd', location: { directory: DIR.replace(/\\/g, '/') } });
  out.steps.postSessionLowerDrive = await call('POST', '/api/session', { title: 'lowerdrive', location: { directory: 'e:' + DIR.slice(1) } });
  for (const k of ['postSessionNoLocation', 'postSessionRelativeDir', 'postSessionTrailingSlash', 'postSessionForwardSlash', 'postSessionLowerDrive']) {
    const st = out.steps[k];
    if (st.json && st.json.data) { st.id = st.json.data.id; st.location = st.json.data.location; st.projectID = st.json.data.projectID; delete st.json; }
  }

  // 10) session.active semantics after writes
  out.steps.activeAfterWork = await call('GET', '/api/session/active?' + qloc(DIR));

  await sleep(300);
  const all = await call('GET', '/api/session?' + qloc(DIR));
  out.cleanupTargets = Array.isArray(all.json && all.json.data) ? all.json.data.map((x) => x.id) : [];
  for (const id of out.cleanupTargets) await call('DELETE', `/api/session/${enc(id)}`);
  out.deleted = out.cleanupTargets.length;

  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('sections=' + Object.keys(out.steps).length + ' deleted=' + out.deleted);
})();
