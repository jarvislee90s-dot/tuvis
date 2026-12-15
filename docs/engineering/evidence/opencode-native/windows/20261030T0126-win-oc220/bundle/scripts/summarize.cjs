const fs = require('fs');
const j = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));
const rows = j.cases.map((c) => {
  const st = c.stateAfter && c.stateAfter.status;
  const ans = c.stateAfter && c.stateAfter.answer ? JSON.stringify(c.stateAfter.answer) : '';
  let err = '';
  if (c.replyBody) err = (c.replyBody._tag || '') + ':' + (c.replyBody.message || JSON.stringify(c.replyBody));
  if (c.createFailed) err = 'CREATE-FAIL ' + c.createFailed.status + ':' + JSON.stringify(c.createFailed.body);
  return [
    String(c.name).padEnd(29),
    String(c.createStatus === undefined ? (c.createFailed ? 'X' : '?') : c.createStatus).padEnd(4),
    String(c.replyStatus === undefined ? '-' : c.replyStatus).padEnd(5),
    String(st === undefined ? (c.answerSent === undefined ? 'n/a' : '?') : st).padEnd(9),
    (ans ? 'ans=' + ans : '').slice(0, 100).padEnd(30),
    String(err).replace(/\s+/g, ' ').slice(0, 120),
  ].join(' | ');
});
console.log('NAME                            | crt | rpl | state    | answer                        | error');
for (const r of rows) console.log(r);
console.log('\ncases=' + j.cases.length + ' session=' + (j.session && j.session.id));
