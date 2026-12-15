// The restart topic pulled e13.before / rs.samples, keys that do not exist in those logs,
// producing null snapshots. Replace with the real key names and rebuild.
const fs = require('fs');
const p = 'probes/build_bundle.cjs';
let s = fs.readFileSync(p, 'utf8');
const jobs = [
  [`  beforeAfter: { round2: (rs.samples || rs).samples ? '见 logs/restart_samples.json' : rs, round5Controlled: { before: e13.before && e13.before.registration, after: e13.afterRestart && e13.afterRestart.registration, oldPasswordProbeStatus: e13.oldPasswordStillWorksAfterRestart } },`,
   `  beforeAfter: {
    round2Samples: rs.samples || rs.records || rs,
    round5ControlledBefore: { stateFileMtimeBefore: e13.stateFileMtimeBefore, globalBaselinePendingAtDirA: e13.globalBaselineCount, savedRuleAfterAlways: e13.savedBeforeRestart, pendingGlobalBeforeRestart: e13.pendingGlobalBeforeRestart, orphanCreated: e13.orphanCreated, ruleFilesBefore: e13.filesHoldingRuleBefore, orphanFilesBefore: e13.filesHoldingOrphanBefore },
    round5ControlledAfter: e13.afterRestart,
    oldPasswordProbeStatusOnNewGeneration: e13.oldPasswordStillWorksAfterRestart,
  },`],
  [`  evidenceDetail: { round5Before: e13.before || null, round5After: e13.afterRestart || null, round4FirstSample: e12.after || null },`,
   `  evidenceDetail: { round4FirstSampleAfterRestart: e12.after || null, round4IdentityChanged: e12.after ? e12.after.identityChanged : null, round5Verdict: e13.verdict || null, round5Cleanup: { rulesDeleted: e13.cleanup, savedFinal: e13.savedFinal, sessionsDeleted: e13.sessionsDeleted, pendingGlobalFinal: e13.pendingGlobalFinal } },`],
];
let done = 0; const miss = [];
for (const [a, b] of jobs) { if (s.includes(a)) { s = s.replace(a, b); done++; } else miss.push(a.slice(0, 60)); }
fs.writeFileSync(p, s);
console.log(JSON.stringify({ replaced: done, missed: miss }));
