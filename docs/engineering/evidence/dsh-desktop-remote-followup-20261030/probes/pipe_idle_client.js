const net = require('node:net');
const name = process.argv[2];
const socket = net.connect('\\\\.\\pipe\\' + name);
let ended = false;
let error = null;
let finished = false;
function finish(extra) {
  if (finished) return;
  finished = true;
  process.stdout.write(JSON.stringify({ nodePid: process.pid, ended, error, destroyed: socket.destroyed, ...extra }) + '\n');
  process.exit(0);
}
socket.on('connect', () => {
  socket.write(JSON.stringify({ type: 'idle-close', pid: process.pid }) + '\n');
});
socket.on('end', () => { ended = true; });
socket.on('error', (err) => { error = err.code || err.message; });
socket.on('close', () => finish({}));
setTimeout(() => finish({ timeout: true }), 3000);
