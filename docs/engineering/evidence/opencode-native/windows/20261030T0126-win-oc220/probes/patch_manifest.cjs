const fs = require('fs');
const p = 'probes/build_bundle.cjs';
let s = fs.readFileSync(p, 'utf8');
const anchor = "  note: '本包由已有五轮材料 + 第六轮两项补证（多附件预算、回包形状）派生；未重复消耗真实模型回合',";
const next = "  note: '本包由已有五轮材料 + 第六轮两项补证（多附件预算、回包形状）派生；未重复消耗真实模型回合',\n  macHandoff: '未完成且应由 Mac 侧执行的项集中在收口报告 §9：windows-closeout-20261031.md#9-交回-mac-侧的执行清单本轮未完成部分的归属建议（契约离线回放 A1-A5、疑版本差异复跑 B1-B4、真实产品验收、需用户裁决项、协议级未做项）',";
if (!s.includes(anchor)) { console.log('anchor missing'); process.exit(1); }
s = s.replace(anchor, next);
fs.writeFileSync(p, s);
console.log('manifest field added');
