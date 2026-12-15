// Round 5, no-model gap fillers:
//  1) fate of a pending permission when its session is deleted (clean control)
//  2) GET /api/permission/saved without projectID (per-project vs aggregated)
//  3) does /api/event honour types= ?
//  4) does /api/event honour location[directory]= ?
//  5) three-way concurrent form reply and permission reply
//  6) leaves one always rule behind so a restart can test persistence
const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const DIRA = path.join(root, 'project');
const DIRB = path.join(root, 'projectB');
for (const d of [DIRA, DIRB]) fs.mkdirSync(d, { recursive: true });

function call(method, reqPath, bodyArg) {
  return new Promise((resolve) => {
    const raw = bodyArg === undefined ? undefined : JSON.stringify(bodyArg);
    const headers = { authorization: auth, accept: 'application/json' };
    if (raw !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(raw); }
    const started = Date.now();
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 40000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json: j, text: d.slice(0, 400) }); });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    if (raw !== undefined) r.write(raw);
    r.end();
  });
}
const enc = encodeURIComponent;
const qloc = (d) => encodeURIComponent('location[directory]') + '=' + enc(d);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'R5-GAPS-' + Date.now(), startedAt: new Date().toISOString(), sections: {}, leftForRestart: {} };

const newSession = async (dir, perms) => {
  const r = await call('POST', '/api/session', { title: 'r5-' + path.basename(dir), location: { directory: dir }, permissions: perms || [{ action: 'shell', resource: '*', effect: 'ask' }] });
  return r.json && r.json.data ? r.json.data : { fail: r.status };
};
const pend = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/permission?` + qloc(DIRA)); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };
const mkPendingPerm = (sid, res, save) => call('POST', `/api/session/${enc(sid)}/permission`, { action: 'shell', resources: [res], save: [save || res] });
const replyPerm = (sid, rid, decision) => call('POST', `/api/session/${enc(sid)}/permission/${enc(rid)}/reply`, { decision });

function sseCollect(pathname, holdMs, activity) {
  return new Promise((resolve) => {
    const chunks = [];
    const req = http.request({ host: u.hostname, port: Number(u.port), path: pathname, method: 'GET', headers: { authorization: auth, accept: 'text/event-stream' }, timeout: holdMs + 20000 }, (res) => {
      res.on('data', (c) => chunks.push(c.toString('utf8')));
      const finish = () => {
        req.destroy();
        const types = [];
        for (const block of chunks.join('').split('\n\n')) {
          if (!block.trim() || block.startsWith(':')) continue;
          const line = block.split('\n').find((x) => x.startsWith('data:'));
          if (!line) continue;
          try { const j = JSON.parse(line.slice(5).trim()); types.push({ type: j.type, sessionID: j.data && j.data.sessionID ? j.data.sessionID.slice(0, 14) : null, location: j.location ? j.location.directory.split(/[\\/]/).pop() : null }); } catch { }
        }
        resolve({ status: res.statusCode, types });
      };
      (async () => { await sleep(400); await activity(); await sleep(holdMs); finish(); })();
    });
    req.on('error', (e) => resolve({ error: String(e), types: [] }));
    req.end();
  });
}

(async () => {
  const sA = await newSession(DIRA);
  const sB = await newSession(DIRB);
  out.sessions = { A: sA.id, Aproject: sA.projectID, B: sB.id, Bproject: sB.projectID };

  // ---------- 1) pending + session deletion, clean control ----------
  const globalBase = await call('GET', '/api/permission/request?' + qloc(DIRA));
  const before = Array.isArray(globalBase.json && globalBase.json.data) ? globalBase.json.data.length : null;
  const c1 = await mkPendingPerm(sA.id, 'cat delete-me.txt');
  const p1 = await pend(sA.id);
  const globalWithPending = await call('GET', '/api/permission/request?' + qloc(DIRA));
  const del = await call('DELETE', `/api/session/${enc(sA.id)}`);
  await sleep(400);
  const globalAfterDelete = await call('GET', '/api/permission/request?' + qloc(DIRA));
  const readAfterDelete = await call('GET', `/api/session/${enc(sA.id)}/permission?` + qloc(DIRA));
  const replyAfterDelete = p1.length ? await replyPerm(sA.id, p1[0].id, 'once') : null;
  out.sections.pendingAfterSessionDelete = {
    globalBaselineAtDirA: before,
    created: c1.json,
    sessionPendingCount: p1.length,
    globalWithPending: Array.isArray(globalWithPending.json && globalWithPending.json.data) ? globalWithPending.json.data.length : globalWithPending.json,
    deleteStatus: del.status,
    globalAfterDelete: Array.isArray(globalAfterDelete.json && globalAfterDelete.json.data) ? globalAfterDelete.json.data.length : globalAfterDelete.json,
    sessionReadAfterDelete: readAfterDelete.status,
    replyAfterDelete: replyAfterDelete ? { status: replyAfterDelete.status, body: replyAfterDelete.json } : null,
    verdict: (Array.isArray(globalAfterDelete.json && globalAfterDelete.json.data) ? globalAfterDelete.json.data.length : -1) === (before === null ? -1 : before) ? 'orphan-cleared' : 'orphan-remains',
  };

  // a fresh session for the rest (the deleted one is gone)
  const s2 = await newSession(DIRA);
  const sid = s2.id;
  out.sessions.work = sid;

  // ---------- 2) saved list without projectID ----------
  const ruleA = 'cat r5-saved-A.txt';
  const ruleB = 'cat r5-saved-B.txt';
  const pa = await mkPendingPerm(sid, ruleA, ruleA);
  const pla = await pend(sid);
  if (pla.length) await replyPerm(sid, pla[0].id, 'always');
  const pb = await mkPendingPerm(sB.id, ruleB, ruleB, DIRB);
  const plbRaw = await call('GET', `/api/session/${enc(sB.id)}/permission?` + qloc(DIRB));
  const plb = Array.isArray(plbRaw.json && plbRaw.json.data) ? plbRaw.json.data : [];
  if (plb.length) await call('POST', `/api/session/${enc(sB.id)}/permission/${enc(plb[0].id)}/reply`, { decision: 'always' });
  const savedNoProject = await call('GET', '/api/permission/saved');
  const savedA = await call('GET', '/api/permission/saved?projectID=' + enc(sA.projectID));
  const savedB = await call('GET', '/api/permission/saved?projectID=' + enc(sB.projectID));
  const shape = (r) => Array.isArray(r.json && r.json.data) ? r.json.data.map((x) => ({ id: x.id, projectID: x.projectID.slice(0, 8), resource: x.resource })) : r.json;
  out.sections.savedScope = {
    createdA: pa.json, createdB: pb.json,
    noProject: { status: savedNoProject.status, rules: shape(savedNoProject) },
    projectA: { status: savedA.status, rules: shape(savedA) },
    projectB: { status: savedB.status, rules: shape(savedB) },
    unknownProject: await call('GET', '/api/permission/saved?projectID=' + enc('nonexistent-project-id')),
  };
  // keep rule A alive for the restart-persistence check; remove B now
  for (const r of (savedB.json && savedB.json.data) || []) await call('DELETE', '/api/permission/saved/' + enc(String(r.id)));
  out.leftForRestart = { projectID: sA.projectID, resource: ruleA, keptFromProject: 'A', removedFromProject: 'B' };

  // ---------- 3) /api/event types= filtering ----------
  const fire3 = async () => {
    const f = await call('POST', `/api/session/${enc(sid)}/form`, { title: 'r5-filter', fields: [{ key: 'q0', type: 'string', required: true }] });
    await mkPendingPerm(sid, 'cat r5-filter.txt');
    await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'R5-QUEUE-PING', delivery: 'queue' });
    if (f.json && f.json.data) await call('DELETE', `/api/session/${enc(sid)}/form/${enc(f.json.data.id)}`);
    const pl = await pend(sid);
    for (const it of pl) await replyPerm(sid, it.id, 'reject');
  };
  const unfiltered = await sseCollect('/api/event', 2500, fire3);
  const filtered = await sseCollect('/api/event?types=' + enc('form.created'), 2500, async () => {
    await call('POST', `/api/session/${enc(sid)}/form`, { title: 'r5-filter2', fields: [{ key: 'q0', type: 'string', required: true }] });
    await mkPendingPerm(sid, 'cat r5-filter2.txt');
    const pl = await pend(sid);
    for (const it of pl) await replyPerm(sid, it.id, 'reject');
  });
  out.sections.eventTypesFilter = {
    unfilteredObserved: unfiltered.types.map((t) => t.type),
    filteredStatus: filtered.status,
    filteredObserved: filtered.types.map((t) => t.type),
    filteredOnlyRequested: filtered.types.every((t) => t.type === 'form.created' || t.type === 'server.connected'),
    verdict: filtered.types.some((t) => t.type !== 'form.created' && t.type !== 'server.connected') ? 'types-filter-IGNORED' : 'types-filter-honoured-or-nothing-fired',
  };

  // ---------- 4) /api/event location= scoping ----------
  const scoped = await sseCollect('/api/event?' + qloc(DIRA), 2800, async () => {
    await call('POST', `/api/session/${enc(sid)}/form`, { title: 'in-A', fields: [{ key: 'q0', type: 'string' }] });
    await call('POST', `/api/session/${enc(sB.id)}/form`, { title: 'in-B', fields: [{ key: 'q0', type: 'string' }] }).then(async (r) => {
      if (r.json && r.json.data) {
        const fl = await call('GET', `/api/session/${enc(sB.id)}/form`);
        const fid = (fl.json.data || [])[0] ? fl.json.data[0].id : r.json.data.id;
        await call('DELETE', `/api/session/${enc(sB.id)}/form/${enc(fid)}`);
      }
    });
  });
  const otherSide = scoped.types.filter((t) => t.sessionID === String(sB.id).slice(0, 14));
  out.sections.eventLocationScope = {
    status: scoped.status,
    observed: scoped.types,
    eventsFromOtherLocation: otherSide.length,
    everyEventCarriesLocation: null,
    verdict: otherSide.length > 0 ? 'location-scope-IGNORED (received events for the other directory)' : 'no cross-location events seen in this window',
  };

  // ---------- 5a) three concurrent form replies ----------
  const cf = await call('POST', `/api/session/${enc(sid)}/form`, { title: 'r5-concurrent3', fields: [{ key: 'q0', type: 'string', required: true }] });
  const cfid = cf.json.data.id;
  const three = await Promise.all([
    replyForm(sid, cfid, { q0: 'CLIENT-1' }),
    replyForm(sid, cfid, { q0: 'CLIENT-2' }),
    replyForm(sid, cfid, { q0: 'CLIENT-3' }),
  ]);
  const cfState = await call('GET', `/api/session/${enc(sid)}/form/${enc(cfid)}`);
  out.sections.concurrentFormReply = {
    statuses: three.map((r) => r.status),
    errors: three.map((r) => (r.json && r.json._tag ? r.json._tag : null)),
    ms: three.map((r) => r.ms),
    finalState: cfState.json && cfState.json.data ? cfState.json.data.state : cfState.status,
    exactlyOneAccepted: three.filter((r) => r.status === 204).length,
  };

  // ---------- 5b) three concurrent permission replies (mixed decisions) ----------
  await mkPendingPerm(sid, 'cat r5-concurrent-perm.txt');
  const listForConc = await pend(sid);
  const rid = listForConc[0].id;
  const threeP = await Promise.all([
    replyPerm(sid, rid, 'once'),
    replyPerm(sid, rid, 'always'),
    replyPerm(sid, rid, 'reject'),
  ]);
  const savedAfterConc = await call('GET', '/api/permission/saved?projectID=' + enc(sA.projectID));
  const afterConc = await pend(sid);
  out.sections.concurrentPermissionReply = {
    requestId: rid,
    statuses: threeP.map((r) => r.status),
    errors: threeP.map((r) => (r.json && r.json._tag ? r.json._tag + ':' + r.json.message : null)),
    ms: threeP.map((r) => r.ms),
    pendingAfter: afterConc.length,
    savedRulesAfter: Array.isArray(savedAfterConc.json && savedAfterConc.json.data) ? savedAfterConc.json.data.map((x) => x.resource) : savedAfterConc.json,
    note: 'which decision won is only knowable from effects: pending cleared + whether an always rule appeared',
  };

  // ---------- 5c) two clients racing cancel vs reply ----------
  const rf = await call('POST', `/api/session/${enc(sid)}/form`, { title: 'r5-cancel-vs-reply', fields: [{ key: 'q0', type: 'string', required: true }] });
  const rfid = rf.json.data.id;
  const race = await Promise.all([
    replyForm(sid, rfid, { q0: 'REPLY-WINS?' }),
    call('DELETE', `/api/session/${enc(sid)}/form/${enc(rfid)}`),
  ]);
  const rState = await call('GET', `/api/session/${enc(sid)}/form/${enc(rfid)}`);
  out.sections.cancelVsReplyRace = {
    reply: { status: race[0].status, error: race[0].json && race[0].json._tag },
    cancel: { status: race[1].status, error: race[1].json && race[1].json._tag },
    finalState: rState.json && rState.json.data ? rState.json.data.state : rState.status,
  };

  // cleanup: reject leftovers, delete project-B session; keep project A rule for restart test
  const leftovers = await pend(sid);
  for (const it of leftovers) await replyPerm(sid, it.id, 'reject');
  const leftoversB = await call('GET', `/api/session/${enc(sB.id)}/permission?` + qloc(DIRB));
  for (const it of (Array.isArray(leftoversB.json && leftoversB.json.data) ? leftoversB.json.data : [])) await call('POST', `/api/session/${enc(sB.id)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
  await call('DELETE', `/api/session/${enc(sB.id)}`);
  await call('DELETE', `/api/session/${enc(sid)}`);
  out.sessionsDeletedAtThisStage = [sid, sB.id];
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('sections=' + Object.keys(out.sections).join(',') + ' | pendingAfterDelete=' + out.sections.pendingAfterSessionDelete.verdict + ' | types=' + out.sections.eventTypesFilter.verdict + ' | location=' + out.sections.eventLocationScope.verdict + ' | formRace204=' + out.sections.concurrentFormReply.exactlyOneAccepted);

  function replyForm(s, f, answer) { return call('POST', `/api/session/${enc(s)}/form/${enc(f)}/reply`, { answer }); }
})();

const replyForm = (s, f, answer) => call('POST', `/api/session/${enc(s)}/form/${enc(f)}/reply`, { answer });
