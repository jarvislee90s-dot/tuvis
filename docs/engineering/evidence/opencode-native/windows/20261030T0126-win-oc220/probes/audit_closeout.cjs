// Completion audit: verify each objective deliverable exists AND carries real content.
const fs = require('fs');
const b = (n) => JSON.parse(fs.readFileSync('bundle/' + n, 'utf8'));
const A = {};
const c = fs.readFileSync('windows-closeout-20261031.md', 'utf8');
A.closeoutReport = {
  bytes: c.length, tableRows: (c.match(/^\| /gm) || []).length,
  hasIndex: c.includes('## 2. 结论索引'), hasThreeState: c.includes('### A. 设计假设成立') && c.includes('### B. 需要修正的设计假设') && c.includes('### C. 尚未确认'),
  hasAttribution: c.includes('版本差异 vs 平台差异'), hasRetraction: c.includes('收回'), hasRound6: c.includes('## 6. 第六轮补证'),
  counts: { A: (c.match(/^\d+\. \*\*§/gm) || []).length, C: (c.match(/^\d+\. `?[^.]*`?$/gm) || []).length },
};
const r = fs.readFileSync('windows-report.md', 'utf8');
A.mainReport = { lines: r.split('\n').length, supersessionNotes: (r.match(/已被第|已补到 n=3|已证|已测：/g) || []).length, crossRefToCloseout: r.includes('windows-closeout-20261031.md'), referencesBundle: r.includes('bundle/') };
const man = b('00-MANIFEST.json');
A.bundle = {
  entries: man.files.length, scripts: man.scripts, everyFileHasSha256: man.files.every((f) => /^[0-9a-f]{64}$/.test(f.sha256)),
  resultsJsonBytes: fs.statSync('bundle/01-results.json').size, openapi220: fs.statSync('bundle/02-openapi-2.2.0.json').size, openapi222: fs.statSync('bundle/03-openapi-2.2.2.json').size, schemaSubset: fs.statSync('bundle/04-schema-subset.json').size,
  paginationHasRequestResponseTermination: !!(b('05-pagination.json').workingRequest && b('05-pagination.json').termination && b('05-pagination.json').observed),
  attachmentsHasUriShapeSize: !!(b('06-attachments.json').uriForms && b('06-attachments.json').nativeReplyShape && b('06-attachments.json').sizes),
  restartHasIdentityCredentialPending: !!(b('07-restart.json').identity && b('07-restart.json').survival && b('07-restart.json').beforeAfter),
  formPermissionHasSessionLocationState: !!(b('08-form-permission.json').sessionScoping && b('08-form-permission.json').formTerminalStates && b('08-form-permission.json').permissionTerminalStates),
  excluded: man.excluded,
};
const res = JSON.parse(fs.readFileSync('results.json', 'utf8'));
A.resultsJson = { keys: Object.keys(res).length, round4: !!res.round4, round5: !!res.round5, round6: !!res.round6, B: res.conclusion.B_mustChangeCommonDesignOrContract.length, C: res.conclusion.C_unverified.length };
A.cleanupRecords = fs.readdirSync('cleanup');
A.probeRootsRemaining = fs.readdirSync('E:/LLMproject').filter((x) => /oc-probe/.test(x)).join(',') || 'NONE';
console.log(JSON.stringify(A, null, 1));
