const { spawn } = require('child_process');
const fs = require('fs');
const path = require('path');

const root = process.argv[2];
const projDir = process.argv[3];
const logDir = process.argv[4];
fs.mkdirSync(projDir, { recursive: true });

const env = { ...process.env };
env.XDG_CONFIG_HOME = path.join(root, 'xdg-config');
env.XDG_DATA_HOME = path.join(root, 'xdg-data');
env.XDG_STATE_HOME = path.join(root, 'xdg-state');
env.XDG_CACHE_HOME = path.join(root, 'xdg-cache');
env.TEMP = path.join(root, 'tmp');
env.TMP = path.join(root, 'tmp');

const child = spawn('conhost.exe', ['cmd.exe', '/k', 'opencode'], {
  cwd: projDir,
  env,
  detached: true,
  stdio: 'ignore',
  windowsHide: false,
});
child.unref();
const rec = {
  startedUtc: new Date().toISOString(),
  conhostPid: child.pid,
  projDir,
  env: {
    XDG_CONFIG_HOME: env.XDG_CONFIG_HOME,
    XDG_DATA_HOME: env.XDG_DATA_HOME,
    XDG_STATE_HOME: env.XDG_STATE_HOME,
    XDG_CACHE_HOME: env.XDG_CACHE_HOME,
    TEMP: env.TEMP,
  },
};
fs.writeFileSync(path.join(logDir, 'start_tui.json'), JSON.stringify(rec, null, 2));
console.log(JSON.stringify(rec, null, 2));
