// Point §0 and §8 at the new Mac handoff section, so the report has one authority for
// “what is left and who runs it”.
const fs = require('fs');
const p = 'windows-closeout-20261031.md';
let s = fs.readFileSync(p, 'utf8');
const jobs = [
  ['| 不重跑已充分实验 | 遵守 | 迟到打断、always 范围、游标协议、字段矩阵、事件类型全部复用旧证据；**第六轮未消耗任何用户 Go 套餐回合**（补证只在自有隔离实例上跑，且取证不依赖模型回答——隔离实例无付费凭据，其免费模型回合会失败，不影响附件/形状结论） |',
   '| 不重跑已充分实验 | 遵守 | 迟到打断、always 范围、游标协议、字段矩阵、事件类型全部复用旧证据；**第六轮未消耗任何用户 Go 套餐回合**（补证只在自有隔离实例上跑，且取证不依赖模型回答——隔离实例无付费凭据，其免费模型回合会失败，不影响附件/形状结论） |\n| 交接未完成项 | 完成 | **§9 交回 Mac 侧的执行清单**：契约离线回放（A1–A5）、四条疑版本差异复跑（B1–B4）、真实产品验收、需用户裁决项、协议级未做项（含“谁做、怎么判”） |'],
  ['2. §4-C 的 11 条需要**Mac 当前版本复跑**才能定性为版本差异或平台差异；建议优先 4 条：重启是否换密码、`idle:failed` 是否存在、`when` 是否拒绝前向引用、queue 是否同链消费。\n3. 源码契约回放、P1 缺陷修复、合并判断不在本轮范围，也不在本报告结论内。本报告不构成 Windows 全链验收，不构成 G1 或双平台产品验收通过。',
   '2. **未完成且应由 Mac 跑的项已集中到 §9**（含每项的动作、判定标准与归属理由）；§4-C 只保留事实性的“尚未确认”清单，勿在两处重复维护。\n3. 源码契约回放、P1 缺陷修复、合并判断不在本轮范围，也不在本报告结论内。本报告不构成 Windows 全链验收，不构成 G1 或双平台产品验收通过。'],
];
let done = 0; const miss = [];
for (const [a, b] of jobs) { if (s.includes(a)) { s = s.replace(a, b); done++; } else miss.push(a.slice(0, 50)); }
fs.writeFileSync(p, s);
console.log(JSON.stringify({ patched: done, missed: miss }));
