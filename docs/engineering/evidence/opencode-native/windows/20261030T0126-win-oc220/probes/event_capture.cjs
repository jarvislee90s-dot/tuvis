const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const durationMs = Number(process.argv[4] || 60000);
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const port = Number(new URL(reg.url).port);
const host = new URL(reg.url).hostname;

const events = [];
const raw = [];
const req = http.request({
  host, port, path: '/api/event', method: 'GET', timeout: 0,
  headers: { authorization: auth, accept: 'text/event-stream' },
}, (res) => {
  console.log('STATUS ' + res.statusCode + ' ' + (res.headers['content-type'] || ''));
  let buf = '';
  res.setEncoding('utf8');
  res.on('data', (chunk) => {
    buf += chunk;
    let idx;
    while ((idx = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, idx).replace(/\r$/, '');
      buf = buf.slice(idx + 1);
      if (!line) continue;
      raw.push(line);
      if (line.startsWith('data:')) {
        const data = line.slice(5).trim();
        try {
          const j = JSON.parse(data);
          const summary = {
            type: j.type,
            id: j.id,
            created: j.created,
            location: j.location,
            dataKeys: j.data && typeof j.data === 'object' ? Object.keys(j.data) : undefined,
            dataType: j.data && j.data.type,
            dataID: j.data && (j.data.id || j.data.sessionID),
            action: j.data && j.data.action,
            status: j.data && j.data.status,
          };
          events.push(summary);
        } catch {
          events.push({ unparsed: data.slice(0, 300) });
        }
      }
    }
  });
});
req.on('error', (e) => console.log('ERROR ' + e));
req.end();

setTimeout(() => {
  req.destroy();
  fs.writeFileSync(outFile, JSON.stringify({ capturedAt: new Date().toISOString(), durationMs, events, rawTail: raw.slice(-80) }, null, 2));
  const counts = {};
  for (const e of events) counts[e.type || 'unparsed'] = (counts[e.type || 'unparsed'] || 0) + 1;
  console.log('EVENT_COUNTS ' + JSON.stringify(counts));
  process.exit(0);
}, durationMs);
