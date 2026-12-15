// Round 5 on the user's Go service: lift the real-turn observations from n=1 to n=3.
// Creates only its own throwaway sessions and deletes them; never touches the user session,
// never calls service stop/start/restart, never prints the credential.
const fs = require('fs');
const path = require('path');
const http = require('http');

const stateFile = process.argv[2];
const outFile = process.argv[3];
const DIR = process.argv[4];
fs.mkdirSync(DIR, { recursive: true });
const reg = JSON.parse(fs.readFileSync(stateFile, 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');

function call(method, reqPath, bodyArg) {
  return new Promise((resolve) => {
    const raw = bodyArg === undefined ? undefined : JSON.stringify(bodyArg);
    const headers = { authorization: auth, accept: 'application/json' };
    if (raw !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(raw); }
    const started = Date.now();
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 180000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json: j, text: d.slice(0, 600) }); });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => { r.destroy(); resolve({ error: 'timeout', ms: Date.now() - started }); });
    if (raw !== undefined) r.write(raw);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'R5-REAL-' + Date.now(), startedAt: new Date().toISOString(), samples: [], created: [], markerPrefix: 'R5-MARKER-' + Date.now() };
const MODEL = { id: 'deepseek-v4.1-flash', providerID: 'opencode-go', variant: 'max' };

const msgs = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/message?limit=40&order=asc`); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };
const activeIds = async () => { const r = await call('GET', '/api/session/active'); return Object.keys((r.json && r.json.data) || {}); };
const inbox = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/inbox`); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };
const pending = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/permission`); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };

async function session(tag, perms) {
  const r = await call('POST', '/api/session', { title: 'r5-' + tag, location: { directory: DIR }, model: MODEL, permissions: perms || [{ action: 'shell', resource: '*', effect: 'allow' }] });
  if (!r.json || !r.json.data) { out.sessionCreateFail = { status: r.status, body: r.text }; return null; }
  out.created.push(r.json.data.id);
  return r.json.data;
}
function digest(arr) {
  return arr.map((m) => {
    const o = { type: m.type };
    if (m.type === 'assistant') { o.finish = m.finish || (m.payload && m.payload.finish); o.tools = (m.content || []).filter((c) => c.type === 'tool').map((c) => ({ tool: c.tool, status: c.state && c.state.status, error: c.state && c.state.error ? c.state.error : null })); o.text = (m.content || []).filter((c) => c.type === 'text').map((c) => c.text).join('').slice(0, 100); }
    if (m.type === 'idle') o.outcome = m.outcome || (m.payload && m.payload.outcome);
    if (m.type === 'user') o.text = String((m.payload && m.payload.text) || m.text || '').slice(0, 50);
    return o;
  });
}

(async () => {
  const cmdFile = 'r5-slow.txt';
  fs.writeFileSync(path.join(DIR, cmdFile), 'R5-SLOW-OUTPUT-LINE\n');

  // ============ sample loop: three repeats of each scenario ============
  for (let round = 1; round <= 3; round++) {
    const rec = { round };

    // --- A: interrupt a running tool (plain) ---
    const sA = await session(`A${round}`);
    if (sA) {
      const t0 = Date.now();
      await call('POST', `/api/session/${enc(sA.id)}/prompt`, { text: `Use the shell tool to run exactly: sleep 18 ; cat ${cmdFile} . Then tell me what it printed.`, delivery: 'steer' });
      await sleep(3000);
      const int = await call('POST', `/api/session/${enc(sA.id)}/interrupt`);
      rec.A = { interruptAtMs: Date.now() - t0, status: int.status, body: int.json, activeRightAfter: (await activeIds()).includes(sA.id) };
      await sleep(2500);
      rec.A.activeLater = (await activeIds()).includes(sA.id);
      rec.A.messages = digest(await msgs(sA.id));
      rec.A.inbox = await inbox(sA.id);
    }

    // --- B: interrupt with resume=true ---
    const sB = await session(`B${round}`);
    if (sB) {
      await call('POST', `/api/session/${enc(sB.id)}/prompt`, { text: `Use the shell tool to run exactly: sleep 18 ; cat ${cmdFile} . Then tell me what it printed.`, delivery: 'steer' });
      await sleep(3000);
      const int = await call('POST', `/api/session/${enc(sB.id)}/interrupt?resume=true`);
      rec.B = { status: int.status, body: int.json, activeRightAfter: (await activeIds()).includes(sB.id) };
      // give it a long window to see whether anything resumes on its own
      await sleep(12000);
      rec.B.activeAfter12s = (await activeIds()).includes(sB.id);
      rec.B.messages = digest(await msgs(sB.id));
      rec.B.inbox = await inbox(sB.id);
      // resume by sending a new prompt: does the interrupted work continue?
      const p2 = await call('POST', `/api/session/${enc(sB.id)}/prompt`, { text: 'Just reply RESUMED and nothing else.', delivery: 'steer' });
      rec.B.followUp = p2.status;
      await sleep(9000);
      rec.B.messagesAfterFollowUp = digest(await msgs(sB.id));
    }

    // --- C: queue item across an interrupt ---
    const sC = await session(`C${round}`);
    if (sC) {
      await call('POST', `/api/session/${enc(sC.id)}/prompt`, { text: `Use the shell tool to run exactly: sleep 12 ; cat ${cmdFile} . Then say FIRST.`, delivery: 'steer' });
      await sleep(1200);
      const q = await call('POST', `/api/session/${enc(sC.id)}/prompt`, { text: 'SECOND-QUEUED reply only SECOND', delivery: 'queue' });
      const qid = q.json && q.json.data ? q.json.data.id : null;
      rec.C = { queuedId: qid, inboxBefore: (await inbox(sC.id)).map((x) => ({ id: x.id, delivery: x.delivery })) };
      const int = await call('POST', `/api/session/${enc(sC.id)}/interrupt`);
      rec.C.interrupt = { status: int.status, body: int.json };
      rec.C.inboxRightAfterInterrupt = (await inbox(sC.id)).map((x) => ({ id: x.id, delivery: x.delivery }));
      await sleep(15000);
      rec.C.inboxAfter15s = (await inbox(sC.id)).map((x) => ({ id: x.id, delivery: x.delivery }));
      rec.C.activeAfter15s = (await activeIds()).includes(sC.id);
      rec.C.messages = digest(await msgs(sC.id));
    }

    // --- D: interrupt fired right when a turn ends (old-turn-end / new-turn-start race) ---
    const sD = await session(`D${round}`);
    if (sD) {
      // first a long turn, then a queued short turn; fire interrupt repeatedly during the handover
      await call('POST', `/api/session/${enc(sD.id)}/prompt`, { text: `Use the shell tool to run exactly: sleep 10 ; cat ${cmdFile} . Then say T1DONE.`, delivery: 'steer' });
      await sleep(1000);
      const q2 = await call('POST', `/api/session/${enc(sD.id)}/prompt`, { text: 'T2 reply only the word T2RESULT', delivery: 'queue' });
      const q2id = q2.json && q2.json.data ? q2.json.data.id : null;
      const fires = [];
      const t0 = Date.now();
      for (let i = 0; i < 90; i++) {
        const isActive = (await activeIds()).includes(sD.id);
        if (i % 3 === 0) {
          const r = await call('POST', `/api/session/${enc(sD.id)}/interrupt`);
          fires.push({ at: Date.now() - t0, interrupted: r.json ? r.json.interrupted : null, wasActive: isActive });
        }
        const ms = await msgs(sD.id);
        if (ms.some((m) => m.type === 'user' && String((m.payload && m.payload.text) || m.text || '').startsWith('T2'))) break;
        await sleep(250);
      }
      rec.D = { fires: fires.slice(-6), totalFires: fires.length, queuedId: q2id };
      await sleep(12000);
      rec.D.messagesFinal = digest(await msgs(sD.id));
      rec.D.inboxFinal = (await inbox(sD.id)).map((x) => ({ id: x.id, delivery: x.delivery }));
    }

    // --- E: native agent asked to use the question tool (does real frm_ carry external/options:[]?) ---
    if (round === 1) {
      const sE = await session(`E${round}`, [{ action: 'shell', resource: '*', effect: 'allow' }]);
      if (sE) {
        await call('POST', `/api/session/${enc(sE.id)}/prompt`, {
          text: 'Use your question tool (ask_user_question / question) to ask me exactly two questions in ONE group: first a single-choice question with options red/green, second a multi-select question with options a/b/c. Do not answer them yourself. After asking, stop and wait.',
          delivery: 'steer',
        });
        let seen = [];
        for (let i = 0; i < 30; i++) {
          await sleep(1000);
          const fl = await call('GET', `/api/session/${enc(sE.id)}/form`);
          seen = Array.isArray(fl.json && fl.json.data) ? fl.json.data : [];
          if (seen.length) break;
        }
        rec.E = { formsSeen: seen.length, raw: seen };
        for (const f of seen) await call('POST', `/api/session/${enc(sE.id)}/form/${enc(f.id)}/reply`, { answer: {} });
        await sleep(2000);
      }
    }

    out.samples.push(rec);
    // clean up this round's sessions
    for (const s of [sA, sB, sC, sD, ...(rec.E ? [] : [])]) {
      if (!s) continue;
      const p = await pending(s.id);
      for (const it of p) await call('POST', `/api/session/${enc(s.id)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
      const ib = await inbox(s.id);
      for (const x of ib) await call('DELETE', `/api/session/${enc(s.id)}/inbox/${enc(x.id)}`);
      await call('DELETE', `/api/session/${enc(s.id)}`);
    }
    if (rec.E && rec.E.sessionId) await call('DELETE', `/api/session/${enc(rec.E.sessionId)}`);
  }

  // final cleanup: every session we created in this test project
  const all = await call('GET', '/api/session?' + encodeURIComponent('location[directory]') + '=' + enc(DIR));
  out.remaining = Array.isArray(all.json && all.json.data) ? all.json.data.map((x) => x.id) : [];
  for (const id of out.remaining) {
    const p = await pending(id);
    for (const it of p) await call('POST', `/api/session/${enc(id)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
    await call('DELETE', `/api/session/${enc(id)}`);
  }
  try { fs.unlinkSync(path.join(DIR, cmdFile)); } catch (e) { out.cmdFileRemoval = String(e.code); }
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('rounds=' + out.samples.length + ' cleaned=' + out.remaining.length);
})();
