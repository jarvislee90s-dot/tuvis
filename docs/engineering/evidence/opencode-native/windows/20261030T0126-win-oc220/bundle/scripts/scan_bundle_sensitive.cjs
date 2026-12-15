// Pre-handoff scan: find anything the Mac side's sensitive-key check would flag.
const fs = require('fs');
const path = require('path');
const PAT = /password|authorization|cookie|api_key|apikey|secret|bearer|token/i;
const hits = [];
function walk(d) {
  for (const e of fs.readdirSync(d, { withFileTypes: true })) {
    const full = path.join(d, e.name);
    if (e.isDirectory()) { walk(full); continue; }
    if (!e.name.endsWith('.json')) continue;
    const j = JSON.parse(fs.readFileSync(full, 'utf8'));
    (function scan(x, p) {
      if (Array.isArray(x)) { x.forEach((v, i) => scan(v, p + '[' + i + ']')); return; }
      if (x && typeof x === 'object') { for (const k of Object.keys(x)) { if (PAT.test(k)) hits.push({ file: path.relative('.', full), keyPath: p + '.' + k, value: typeof x[k] === 'object' ? JSON.stringify(x[k]).slice(0, 60) : String(x[k]).slice(0, 60) }); scan(x[k], p + '.' + k); } }
    })(j, '');
  }
}
walk('.');
console.log('sensitive-key hits: ' + hits.length);
for (const h of hits) console.log('  ' + h.file + ' :: ' + h.keyPath + ' = ' + h.value);
// raw-text checks
const txt = [];
(function walk2(d) { for (const e of fs.readdirSync(d, { withFileTypes: true })) { const full = path.join(d, e.name); if (e.isDirectory()) { walk2(full); continue; } const s = fs.readFileSync(full, 'utf8'); const rep = { usersPaths: (s.match(/[A-Za-z]:\\Users\\/g) || []).length + (s.match(/[A-Za-z]:\/Users\//g) || []).length, sesIds: (s.match(/ses_[A-Za-z0-9]{6,}/g) || []).length, msgIds: (s.match(/msg_[A-Za-z0-9]{6,}/g) || []).length, base64Long: (s.match(/[A-Za-z0-9+/]{400,}={0,2}/g) || []).length, host: /MateBook16s|bunny/i.test(s) }; if (Object.values(rep).some((v) => v === true || v > 0)) txt.push({ file: path.relative('.', full), ...rep }); } })('.');
console.log('\nraw-text findings:'); for (const t of txt) console.log('  ' + JSON.stringify(t));
