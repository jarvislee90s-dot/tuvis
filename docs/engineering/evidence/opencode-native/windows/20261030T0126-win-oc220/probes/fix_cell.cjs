const fs = require('fs');
const p = 'windows-closeout-20261031.md';
let s = fs.readFileSync(p, 'utf8');
const before = s;
s = s.split('logs/ext19/ext16').join('logs/ext19_multi_attach.json');
fs.writeFileSync(p, s);
console.log(JSON.stringify({ replaced: before !== s, stillPresent: s.includes('ext19/ext16') }));
