const fs = require('fs');
const path = require('path');

const root = process.argv[2];
const stateFile = path.join(root, 'xdg-state', 'opencode', 'service.json');
const cfgFile = path.join(root, 'xdg-config', 'opencode', 'service.json');

function describe(value) {
  if (value === null) return 'null';
  if (Array.isArray(value)) return { type: 'array', length: value.length };
  if (typeof value === 'object') {
    const out = {};
    for (const [k, v] of Object.entries(value)) out[k] = describe(v);
    return out;
  }
  if (typeof value === 'string') {
    const looksUrl = /^https?:\/\//.test(value);
    if (looksUrl) {
      try {
        const u = new URL(value);
        return { type: 'string', kind: 'url', protocol: u.protocol, host: u.hostname, port: u.port, path: u.pathname };
      } catch {
        return { type: 'string', kind: 'url-unparsed', length: value.length };
      }
    }
    const looksUuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value);
    return {
      type: 'string',
      length: value.length,
      kind: looksUuid ? 'uuid' : 'opaque',
      redacted: looksUuid ? value.slice(0, 8) + '…' : '<redacted>',
    };
  }
  return { type: typeof value, value: typeof value === 'number' || typeof value === 'boolean' ? value : undefined };
}

function readShape(file) {
  if (!fs.existsSync(file)) return { exists: false };
  const raw = fs.readFileSync(file, 'utf8');
  let parsed;
  try { parsed = JSON.parse(raw); } catch (e) { return { exists: true, parseError: String(e), bytes: raw.length }; }
  return { exists: true, bytes: raw.length, mtimeUtc: fs.statSync(file).mtime.toISOString(), shape: describe(parsed) };
}

const result = {
  sanitizedAt: new Date().toISOString(),
  stateServiceJson: readShape(stateFile),
  configServiceJson: readShape(cfgFile),
};
console.log(JSON.stringify(result, null, 2));
