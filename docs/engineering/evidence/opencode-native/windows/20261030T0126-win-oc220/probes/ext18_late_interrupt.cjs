// Round 5, final: does an interrupt intended for turn 1 land on turn 2?
// ext17 showed the queued turn is consumed with NO idle boundary (one continuous execution),
// so the only way to test the handover is: wait until turn 1's answer exists, then interrupt
// while the queued long tool call is running, and see whose record gets the interrupted state.
const fs = require('fs');
const path = require('path');
const http = require('http');

const stateFile = process.argv[2];
const outFile = process.argv[3];
const DIR = process.argv[4];
const reg = JSON.parse(fs.readFileSync(stateFile, 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
fs.mkdirSync(DIR, { recursive: true });
fs.writeFileSync(path.join(DIR, 'r5-late.txt'), 'LATE-TURN-OUTPUT\n');

function call(method, reqPath, bodyArg) {
  return new Promise((resolve) => {
    const raw = bodyArg === undefined ? undefined : JSON.stringify(bodyArg);
    const headers = { authorization: auth, accept: 'application/json' };
    if (raw !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(raw); }
    const started = Date.now();
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 180000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json: j }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    if (raw !== undefined) r.write(raw);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const MODEL = { id: 'deepseek-v4.1-flash', providerID: 'opencode-go', variant: 'max' };
const out = { runId: 'R5-LATE-INTERRUPT-' + Date.now(), startedAt: new Date().toISOString(), samples: [], created: [] };
const msgs = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/message?limit=40&order=asc`); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };
const activeOf = async (sid) => { const r = await call('GET', '/api/session/active'); return !!(r.json && r.json.data && r.json.data[sid]); };

(async () => {
  for (let round = 1; round <= 3; round++) {
    const c = await call('POST', '/api/session', { title: 'r5-late-' + round, location: { directory: DIR }, model: MODEL, permissions: [{ action: 'shell', resource: '*', effect: 'allow' }] });
    const sid = c.json.data.id;
    out.created.push(sid);
    const rec = { round, sessionID: sid };
    const t0 = Date.now();

    await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Reply with exactly the word ONE and nothing else.', delivery: 'steer' });
    const q = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Use the shell tool to run exactly: sleep 20 ; cat r5-late.txt . Then tell me what it printed.', delivery: 'queue' });
    rec.queuedId = q.json && q.json.data ? q.json.data.id : null;

    // 1) wait until turn 1's answer text exists (turn 1 is over, turn 2 is now running)
    let turn1AnsweredAt = null;
    for (let i = 0; i < 240; i++) {
      const arr = await msgs(sid);
      const a = arr.find((m) => m.type === 'assistant' && ((m.content || []).some((x) => x.type === 'text' && /ONE/.test(x.text || ''))));
      if (a) { turn1AnsweredAt = Date.now() - t0; break; }
      await sleep(120);
    }
    rec.turn1AnsweredAtMs = turn1AnsweredAt;

    // 2) confirm the queued user message is already in the record (i.e. turn 2 started)
    const qInRecord = await call('GET', `/api/session/${enc(sid)}/message/${enc(rec.queuedId)}`);
    rec.queuedAlreadyInMessages = qInRecord.status;
    rec.activeBeforeInterrupt = await activeOf(sid);

    // 3) small delay so we are inside turn 2's 20s sleep, then interrupt
    await sleep(2000);
    const int = await call('POST', `/api/session/${enc(sid)}/interrupt`);
    rec.interrupt = { atMs: Date.now() - t0, status: int.status, body: int.json, activeRightAfter: await activeOf(sid) };
    await sleep(6000);
    rec.activeLater = await activeOf(sid);

    const arr = await msgs(sid);
    rec.records = arr.map((m) => {
      const o = { type: m.type };
      if (m.type === 'user') { const t = String((m.payload && m.payload.text) || m.text || ''); o.text = t.slice(0, 34); o.isQueuedTurn = m.id === rec.queuedId; }
      if (m.type === 'assistant') { o.finish = m.finish || (m.payload && m.payload.finish); o.text = (m.content || []).filter((x) => x.type === 'text').map((x) => x.text).join('').slice(0, 40); o.tools = (m.content || []).filter((x) => x.type === 'tool').map((x) => ({ tool: x.tool, status: x.state && x.state.status, err: x.state && x.state.error ? (x.state.error.message || x.state.error.type) : null })); }
      if (m.type === 'idle') o.outcome = m.outcome || (m.payload && m.payload.outcome);
      return o;
    });
    rec.inboxFinal = (await call('GET', `/api/session/${enc(sid)}/inbox`)).json;
    rec.idleCount = rec.records.filter((r) => r.type === 'idle').length;
    rec.turn2ProducedAnswer = rec.records.some((r) => r.type === 'assistant' && /LATE-TURN-OUTPUT|printed/i.test(r.text || ''));
    out.samples.push(rec);
    await call('DELETE', `/api/session/${enc(sid)}`);
  }

  // control: same shape, no interrupt at all (already observed in ext17, kept as a check)
  const all = await call('GET', '/api/session?' + encodeURIComponent('location[directory]') + '=' + enc(DIR));
  out.leftover = Array.isArray(all.json && all.json.data) ? all.json.data.map((x) => x.id) : [];
  for (const id of out.leftover) await call('DELETE', `/api/session/${enc(id)}`);
  try { fs.unlinkSync(path.join(DIR, 'r5-late.txt')); } catch (e) { out.fileRemoval = String(e.code); }
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(out.samples.map((s) => `R${s.round}: t1ans@${s.turn1AnsweredAtMs}ms queuedInMsgs=${s.queuedAlreadyInMessages} activeBefore=${s.activeBeforeInterrupt} interrupt=${JSON.stringify(s.interrupt.body)}@${s.interrupt.atMs}ms turn2Answer=${s.turn2ProducedAnswer} outcomes=${JSON.stringify(s.records.filter((r) => r.type === 'idle').map((r) => r.outcome))}`).join('\n'));
})();
