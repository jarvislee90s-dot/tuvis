// Strips the user's own session identifiers from the preflight log: that file was a
// read-only enumeration of the user's service and must not publish their project paths.
const fs = require('fs');
const p = process.argv[2];
let s = fs.readFileSync(p, 'utf8');
const before = s;
s = s.replace(/titles=\[[\s\S]*?\]\n/g, 'titles=<REDACTED: user session ids, dirs and agents are not product evidence>\n');
s = s.replace(/ses_[A-Za-z0-9]+/g, '<REDACTED_SESSION_ID>');
fs.writeFileSync(p, s);
console.log(JSON.stringify({ changed: before !== s, bytesBefore: before.length, bytesAfter: s.length }));
