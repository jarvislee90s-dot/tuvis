const fs = require('fs');
const http = require('http');
const stateFile = process.argv[2];
const reg = JSON.parse(fs.readFileSync(stateFile, 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
function call(method, reqPath) {
  return new Promise((resolve) => {
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers: { authorization: auth, accept: 'application/json' }, timeout: 20000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = JSON.parse(d); } catch { j = undefined; } resolve({ status: res.statusCode, json: j, text: d.slice(0, 200) }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.end();
  });
}
(async () => {
  const info = await call('GET', '/api/info');
  console.log('info: status=' + info.status + ' version=' + (info.json ? info.json.version : '?') + ' pid=' + (info.json ? info.json.pid : '?') + ' regPid=' + reg.pid + ' samePid=' + (info.json && info.json.pid === reg.pid) + ' url=' + reg.url + ' caps=' + JSON.stringify(info.json && info.json.capabilities));
  const sess = await call('GET', '/api/session');
  const list = Array.isArray(sess.json && sess.json.data) ? sess.json.data : [];
  console.log('sessions total=' + list.length + ' titles=' + JSON.stringify(list.slice(0, 6).map((s) => ({ id: s.id, dir: s.location && s.location.directory, agent: s.agent }))));
  const prov = await call('GET', '/api/provider');
  console.log('providers: ' + JSON.stringify((prov.json && prov.json.data || []).map((p) => p.id)));
  const models = await call('GET', '/api/model');
  const md = (models.json && models.json.data) || [];
  console.log('models total=' + md.length + ' first=' + JSON.stringify(md.slice(0, 3).map((m) => ({ id: m.id, p: m.providerID, variants: m.variants }))));
  const goModels = md.filter((m) => /go/i.test(m.providerID || ''));
  console.log('go-ish models=' + JSON.stringify(goModels.map((m) => ({ id: m.id, p: m.providerID, variants: m.variants, enabled: m.enabled })).slice(0, 12)));
  const act = await call('GET', '/api/session/active');
  console.log('active=' + JSON.stringify(act.json));
  const forms = await call('GET', '/api/form');
  const perms = await call('GET', '/api/permission/request');
  console.log('global pending forms=' + JSON.stringify(forms.json && forms.json.data ? forms.json.data.length : forms.json) + ' permissions=' + JSON.stringify(perms.json && perms.json.data ? perms.json.data.length : perms.json));
  const saved = await call('GET', '/api/permission/saved');
  console.log('saved-no-project=' + JSON.stringify(saved.json).slice(0, 400));
})();
