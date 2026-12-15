// Round 5 final item: the old-turn-end / new-turn-start handover race.
// Observed earlier: a queue item IS delivered when turn 1 finishes naturally, but is NOT
// consumed when turn 1 was interrupted. So the dangerous window is the handover itself.
// 3 samples on the user's Go service; own sessions only; deleted afterwards.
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
fs.writeFileSync(path.join(DIR, 'r5-handover.txt'), 'HANDOVER-OUTPUT-LINE\n');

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
const out = { runId: 'R5-HANDOVER-' + Date.now(), startedAt: new Date().toISOString(), samples: [], created: [] };

const msgs = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/message?limit=40&order=asc`); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };
const active = async (sid) => { const r = await call('GET', '/api/session/active'); return !!(r.json && r.json.data && r.json.data[sid]); };

(async () => {
  for (let round = 1; round <= 3; round++) {
    const c = await call('POST', '/api/session', { title: 'r5-handover-' + round, location: { directory: DIR }, model: MODEL, permissions: [{ action: 'shell', resource: '*', effect: 'allow' }] });
    if (!c.json || !c.json.data) { out.createFail = c.status; break; }
    const sid = c.json.data.id;
    out.created.push(sid);
    const rec = { round, sessionID: sid };

    // turn 1: a short, fast turn (we do NOT want to interrupt this one)
    await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Reply with exactly the word ONE and nothing else.', delivery: 'steer' });
    // turn 2 queued behind it: long enough to observe whether an interrupt kills it
    const q = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'Use the shell tool to run exactly: sleep 15 ; cat r5-handover.txt . Then tell me what it printed.', delivery: 'queue' });
    rec.queuedId = q.json && q.json.data ? q.json.data.id : null;

    // watch the handover: wait until turn 1's idle appears, then until active flips back on
    const timeline = [];
    let turn1IdleAt = null, turn2StartedAt = null;
    const t0 = Date.now();
    while (Date.now() - t0 < 45000) {
      const arr = await msgs(sid);
      const idles = arr.filter((m) => m.type === 'idle');
      if (turn1IdleAt === null && idles.length) turn1IdleAt = Date.now() - t0;
      const isActive = await active(sid);
      if (turn1IdleAt !== null && isActive && turn2StartedAt === null) {
        turn2StartedAt = Date.now() - t0;
        timeline.push({ event: 'turn2 started', atMs: turn2StartedAt, idlesSoFar: idles.length });
        break;
      }
      if (turn1IdleAt !== null && !isActive && Date.now() - t0 > turn1IdleAt + 6000) {
        timeline.push({ event: 'no turn2 auto-start within 6s of turn1 idle', atMs: Date.now() - t0 });
        break;
      }
      await sleep(120);
    }
    rec.turn1IdleAtMs = turn1IdleAt;
    rec.turn2StartedAtMs = turn2StartedAt;

    if (turn2StartedAt !== null) {
      // now: fire an interrupt that the user "meant" for turn 1, arriving after turn 2 began
      await sleep(1500);
      const int = await call('POST', `/api/session/${enc(sid)}/interrupt`);
      rec.interruptDuringTurn2 = { status: int.status, body: int.json, atMs: Date.now() - t0, activeRightAfter: await active(sid) };
      await sleep(9000);
      rec.activeAfter9s = await active(sid);
    }
    const arr = await msgs(sid);
    rec.digest = arr.map((m) => {
      const o = { type: m.type };
      if (m.type === 'user') o.text = String((m.payload && m.payload.text) || m.text || '').slice(0, 40);
      if (m.type === 'assistant') { o.finish = m.finish || (m.payload && m.payload.finish); o.text = (m.content || []).filter((x) => x.type === 'text').map((x) => x.text).join('').slice(0, 60); o.tools = (m.content || []).filter((x) => x.type === 'tool').map((x) => ({ tool: x.tool, status: x.state && x.state.status, err: x.state && x.state.error ? x.state.error : null })); }
      if (m.type === 'idle') o.outcome = m.outcome || (m.payload && m.payload.outcome);
      return o;
    });
    rec.inboxNow = (await call('GET', `/api/session/${enc(sid)}/inbox`)).json;
    rec.timeline = timeline;
    out.samples.push(rec);

    await call('DELETE', `/api/session/${enc(sid)}`);
  }

  const all = await call('GET', '/api/session?' + encodeURIComponent('location[directory]') + '=' + enc(DIR));
  out.leftover = Array.isArray(all.json && all.json.data) ? all.json.data.map((x) => x.id) : [];
  for (const id of out.leftover) await call('DELETE', `/api/session/${enc(id)}`);
  try { fs.unlinkSync(path.join(DIR, 'r5-handover.txt')); } catch (e) { out.txtRemoval = String(e.code); }
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(out.samples.map((s) => `R${s.round}: t1idle=${s.turn1IdleAtMs}ms t2start=${s.turn2StartedAtMs}ms interrupt=${JSON.stringify(s.interruptDuringTurn2 && s.interruptDuringTurn2.body)} outcomes=${JSON.stringify(s.digest.filter((d) => d.type === 'idle').map((d) => d.outcome))}`).join('\n'));
})();
