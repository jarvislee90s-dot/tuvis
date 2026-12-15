// Round-4 real-turn probe on the user's own OpenCode Go service.
// Only creates/deletes its own throwaway sessions; never touches the user's session,
// never calls service stop/start/restart, never prints the credential.
const fs = require('fs');
const path = require('path');
const http = require('http');

const stateFile = process.argv[2];
const outFile = process.argv[3];
const projRoot = process.argv[4];
const reg = JSON.parse(fs.readFileSync(stateFile, 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const DIR = projRoot;
fs.mkdirSync(DIR, { recursive: true });
const TARGET = path.join(DIR, 'go-probe-always.txt');
const MARKER = 'GO-ALWAYS-MARKER-' + Date.now();
fs.writeFileSync(TARGET, MARKER + ' content\n');
const SLOW = path.join(DIR, 'go-probe-slow.txt');

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 120000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json, text: d.slice(0, 1500) }); });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => { r.destroy(); resolve({ error: 'timeout', ms: Date.now() - started }); });
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'EXT7-REAL-' + Date.now(), startedAt: new Date().toISOString(), marker: MARKER, dir: DIR, sections: {}, createdSessions: [], createdSavedRules: [] };

const MODEL = { id: 'deepseek-v4.1-flash', providerID: 'opencode-go', variant: 'max' };

async function newSession(title, perms) {
  const r = await call('POST', '/api/session', { title, location: { directory: DIR }, model: MODEL, permissions: perms || [{ action: 'shell', resource: '*', effect: 'ask' }] });
  if (!r.json || !r.json.data) { out.sections.sessionCreateFail = { status: r.status, body: r.text }; return null; }
  out.createdSessions.push(r.json.data.id);
  return r.json.data;
}
const msgs = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/message?limit=60&order=asc`); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };
const pending = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/permission`); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };
const active = async (sid) => { const r = await call('GET', '/api/session/active'); return r.json && r.json.data ? !!r.json.data[sid] : false; };

async function waitToolOrIdle(sid, ms, pred) {
  const t0 = Date.now();
  while (Date.now() - t0 < ms) {
    const arr = await msgs(sid);
    const hit = arr.find(pred);
    if (hit) return { hit, waitedMs: Date.now() - t0, arr };
    await sleep(200);
  }
  return { hit: null, waitedMs: Date.now() - t0, arr: await msgs(sid) };
}
function summarize(arr) {
  return arr.map((m) => {
    const s = { type: m.type };
    if (m.type === 'assistant') {
      s.finish = m.finish || (m.payload && m.payload.finish);
      s.tools = (m.content || []).filter((c) => c.type === 'tool').map((c) => ({ tool: c.tool, status: c.state && c.state.status, exit: c.state && c.state.output ? String(c.state.output).slice(0, 60) : null, err: c.state && c.state.error ? c.state.error : null }));
      s.text = (m.content || []).filter((c) => c.type === 'text').map((c) => c.text).join('').slice(0, 120);
    }
    if (m.type === 'idle') s.outcome = m.outcome || (m.payload && m.payload.outcome);
    if (m.type === 'user') s.text = String((m.payload && m.payload.text) || m.text || '').slice(0, 60);
    if (m.type === 'compaction' || m.type === 'synthetic') s.kind = m.type;
    return s;
  });
}

(async () => {
  // ---------- A. always end-to-end with a REAL tool, then cleanup of the saved rule
  const sA = await newSession('ext7-always');
  if (sA) {
    const sid = sA.id;
    const before = await call('GET', '/api/permission/saved?projectID=' + enc(sA.projectID));
    out.sections.alwaysReal = { projectID: sA.projectID, savedBefore: before.json };
    const p = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: `Use the shell tool to run exactly this single command and nothing else: cat go-probe-always.txt  — then tell me the first word of its output.`, delivery: 'steer' });
    out.sections.alwaysReal.prompt = { status: p.status, ms: p.ms };
    const got = await waitToolOrIdle(sid, 45000, (m) => m.type === 'idle');
    const pend = await pending(sid);
    out.sections.alwaysReal.pending = pend;
    if (pend.length) {
      const rp = await call('POST', `/api/session/${enc(sid)}/permission/${enc(pend[0].id)}/reply`, { decision: 'always' });
      out.sections.alwaysReal.replyAlways = { status: rp.status, ms: rp.ms };
      const after = await waitToolOrIdle(sid, 90000, (m) => m.type === 'idle');
      out.sections.alwaysReal.messagesAfter = summarize(after.arr);
      out.sections.alwaysReal.waitedMs = after.waitedMs;
      const sv = await call('GET', '/api/permission/saved?projectID=' + enc(sA.projectID));
      out.sections.alwaysReal.savedAfterAlways = sv.json;
      if (sv.json && Array.isArray(sv.json.data)) for (const r of sv.json.data) out.createdSavedRules.push(r.id);
      // native create-based coverage check (no extra model turn)
      const covExact = await call('POST', `/api/session/${enc(sid)}/permission`, { action: 'shell', resources: ['cat go-probe-always.txt'], save: ['cat go-probe-always.txt'] });
      const covOther = await call('POST', `/api/session/${enc(sid)}/permission`, { action: 'shell', resources: ['cat OTHER.txt'], save: ['cat OTHER.txt'] });
      out.sections.alwaysReal.coverage = { sameCommand: covExact.json, otherCommand: covOther.json };
      // delete saved rule -> ask again
      for (const id of out.createdSavedRules) { const d = await call('DELETE', '/api/permission/saved/' + enc(String(id))); out.sections.alwaysReal['deleteSaved-' + id] = d.status; }
      const backToAsk = await call('POST', `/api/session/${enc(sid)}/permission`, { action: 'shell', resources: ['cat go-probe-always.txt'], save: ['cat go-probe-always.txt'] });
      out.sections.alwaysReal.afterDelete = backToAsk.json;
      out.sections.alwaysReal.savedFinal = (await call('GET', '/api/permission/saved?projectID=' + enc(sA.projectID))).json;
      const leftover = await pending(sid);
      for (const it of leftover) await call('POST', `/api/session/${enc(sid)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
    } else {
      out.sections.alwaysReal.note = 'no pending request appeared';
      out.sections.alwaysReal.messages = summarize(got.arr);
    }
  }

  // ---------- B. M5 interrupt while a real tool is running
  const sB = await newSession('ext7-interrupt', [{ action: 'shell', resource: '*', effect: 'allow' }]);
  if (sB) {
    const sid = sB.id;
    const t0 = Date.now();
    const p = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Use the shell tool to run exactly this command: sleep 20 ; echo SLOW-DONE . Wait for it to finish, then tell me what it printed.', delivery: 'steer' });
    await sleep(3500);
    const int1 = await call('POST', `/api/session/${enc(sid)}/interrupt`);
    out.sections.interruptRunning = {
      prompt: { status: p.status, ms: p.ms },
      interruptAtMs: Date.now() - t0,
      interrupt: { status: int1.status, ms: int1.ms, body: int1.json },
      activeRightAfter: await active(sid),
    };
    await sleep(2500);
    out.sections.interruptRunning.messages = summarize(await msgs(sid));
    out.sections.interruptRunning.activeLater = await active(sid);
    out.sections.interruptRunning.inbox = (await call('GET', `/api/session/${enc(sid)}/inbox`)).json;
  }

  // ---------- C. queued item survives interrupt of the running turn
  const sC = await newSession('ext7-queue', [{ action: 'shell', resource: '*', effect: 'allow' }]);
  if (sC) {
    const sid = sC.id;
    const p1 = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Use the shell tool to run exactly: sleep 12 ; echo FIRST-DONE . Then say OK.', delivery: 'steer' });
    await sleep(1200);
    const p2 = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'SECOND-QUEUED reply only the word SECOND', delivery: 'queue' });
    const inboxBefore = await call('GET', `/api/session/${enc(sid)}/inbox`);
    const int = await call('POST', `/api/session/${enc(sid)}/interrupt`);
    out.sections.queueAcrossInterrupt = {
      p1: p1.status, p2: { status: p2.status, body: p2.json },
      inboxBeforeInterrupt: inboxBefore.json,
      interrupt: { status: int.status, body: int.json },
    };
    await sleep(12000);
    out.sections.queueAcrossInterrupt.inboxLater = (await call('GET', `/api/session/${enc(sid)}/inbox`)).json;
    out.sections.queueAcrossInterrupt.messages = summarize(await msgs(sid));
    out.sections.queueAcrossInterrupt.active = await active(sid);
  }

  // ---------- D. interrupt?resume=true semantics + late interrupt after natural end
  const sD = await newSession('ext7-resume', [{ action: 'shell', resource: '*', effect: 'allow' }]);
  if (sD) {
    const sid = sD.id;
    const p = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Use the shell tool to run exactly: sleep 15 ; echo RESUME-SLOW . Then tell me the output.', delivery: 'steer' });
    await sleep(2500);
    const ir = await call('POST', `/api/session/${enc(sid)}/interrupt?resume=true`);
    out.sections.interruptResume = { prompt: p.status, interruptResume: { status: ir.status, ms: ir.ms, body: ir.json }, activeAfter: await active(sid) };
    await sleep(4000);
    out.sections.interruptResume.activeLater = await active(sid);
    out.sections.interruptResume.messages = summarize(await msgs(sid));
    // now a short turn, then interrupt repeatedly to probe the end/start race
    const p2 = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Reply with exactly the word ALPHA and nothing else.', delivery: 'steer' });
    const t0 = Date.now();
    const spams = [];
    for (let i = 0; i < 25; i++) {
      const r = await call('POST', `/api/session/${enc(sid)}/interrupt`);
      spams.push({ at: Date.now() - t0, status: r.status, interrupted: r.json ? r.json.interrupted : null });
      if (spams.length > 3 && !spams[spams.length - 1].interrupted && !(await active(sid))) break;
      await sleep(150);
    }
    out.sections.endRace = { prompt: p2.status, interrupts: spams };
    await sleep(6000);
    out.sections.endRace.messagesFinal = summarize(await msgs(sid));
    out.sections.endRace.active = await active(sid);
  }

  // ---------- E. M9 agent/plan permission semantics via native create (no model turns)
  const sE = await newSession('ext7-mode', [{ action: 'shell', resource: '*', effect: 'ask' }]);
  if (sE) {
    const sid = sE.id;
    const agents = await call('GET', '/api/agent?' + enc('location[directory]') + '=' + enc(DIR));
    out.sections.modes = { agents: (agents.json && agents.json.data || []).map((a) => ({ id: a.id, mode: a.mode, hidden: a.hidden, permissions: a.permissions })) };
    for (const agent of ['build', 'plan']) {
      const sw = await call('POST', `/api/session/${enc(sid)}/agent`, { agent });
      const sess = await call('GET', `/api/session/${enc(sid)}`);
      const probes = {};
      for (const [action, resource] of [['shell', 'cat x.txt'], ['edit', 'a/file.ts'], ['write', 'a/new.ts'], ['read', '.env'], ['webfetch', 'https://example.com'], ['question', '*'], ['task', 'general']]) {
        const c = await call('POST', `/api/session/${enc(sid)}/permission`, { action, resources: [resource], save: [resource] });
        probes[action + ':' + resource] = c.json && c.json.data ? c.json.data.effect : c.json;
      }
      // same probes but with the agent passed explicitly on the request
      const probesExplicit = {};
      for (const [action, resource] of [['edit', 'a/file.ts'], ['write', 'a/new.ts'], ['task', 'general'], ['webfetch', 'https://example.com']]) {
        const c = await call('POST', `/api/session/${enc(sid)}/permission`, { action, resources: [resource], save: [resource], agent });
        probesExplicit[action + '(agent=' + agent + ')'] = c.json && c.json.data ? c.json.data.effect : c.json;
      }
      // and with the OTHER agent named explicitly
      const other = agent === 'build' ? 'plan' : 'build';
      const probesOther = {};
      for (const [action, resource] of [['edit', 'a/file.ts'], ['task', 'general']]) {
        const c = await call('POST', `/api/session/${enc(sid)}/permission`, { action, resources: [resource], save: [resource], agent: other });
        probesOther[action + '(agent=' + other + ')'] = c.json && c.json.data ? c.json.data.effect : c.json;
      }
      const leftovers = await pending(sid);
      for (const it of leftovers) await call('POST', `/api/session/${enc(sid)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
      out.sections.modes['on-' + agent] = { switchStatus: sw.status, sessionAgent: sess.json.data ? sess.json.data.agent : null, effects: probes, effectsExplicitAgent: probesExplicit, effectsOtherAgent: probesOther, sessionPermissions: sess.json.data ? sess.json.data.permissions : null };
    }
  }

  // ---------- F. bogus model accepted by 204: what does a real turn do?
  const sF = await newSession('ext7-badmodel', [{ action: 'shell', resource: '*', effect: 'allow' }]);
  if (sF) {
    const sid = sF.id;
    const sw = await call('POST', `/api/session/${enc(sid)}/model`, { model: { id: 'definitely-not-a-model', providerID: 'opencode-go' } });
    const p = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Reply with the word BETA only.', delivery: 'steer' });
    out.sections.bogusModel = { switchStatus: sw.status, prompt: { status: p.status, body: String(p.text).slice(0, 300) } };
    await sleep(6000);
    out.sections.bogusModel.messages = summarize(await msgs(sid));
  }

  // ---------- cleanup: only our own sessions
  for (const sid of out.createdSessions) {
    const pp = await pending(sid);
    for (const it of pp) await call('POST', `/api/session/${enc(sid)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
    const d = await call('DELETE', `/api/session/${enc(sid)}`);
    out['delete-' + sid] = d.status;
  }
  const svAll = await call('GET', '/api/permission/saved?projectID=' + enc(sA ? sA.projectID : ''));
  out.sections.finalSaved = svAll.json;
  out.deletedFiles = [];
  for (const f of [TARGET, SLOW]) { try { if (fs.existsSync(f)) { fs.unlinkSync(f); out.deletedFiles.push(f); } } catch (e) { out.deletedFiles.push(f + ' FAIL ' + e.code); } }
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('sessions=' + out.createdSessions.length + ' sections=' + Object.keys(out.sections).join(','));
})();
