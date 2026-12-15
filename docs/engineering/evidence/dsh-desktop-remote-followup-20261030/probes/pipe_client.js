const net = require('node:net');

const name = process.argv[2];
const pipePath = '\\\\.\\pipe\\' + name;
const nonce = process.argv[3] || 'nonce-missing';

function connect() {
  return new Promise((resolve, reject) => {
    const socket = net.connect(pipePath);
    const onError = (err) => { socket.destroy(); reject(err); };
    socket.once('error', onError);
    socket.once('connect', () => {
      socket.removeListener('error', onError);
      resolve(socket);
    });
  });
}

function lineReader(socket) {
  let buffer = '';
  const waiters = [];
  socket.setEncoding('utf8');
  socket.on('data', (chunk) => {
    buffer += chunk;
    let index;
    while ((index = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      const waiter = waiters.shift();
      if (waiter) waiter.resolve(line);
    }
  });
  socket.on('end', () => {
    while (waiters.length > 0) waiters.shift().reject(new Error('eof'));
  });
  socket.on('error', (err) => {
    while (waiters.length > 0) waiters.shift().reject(err);
  });
  return () => new Promise((resolve, reject) => waiters.push({ resolve, reject }));
}

async function scenarioHello() {
  const socket = await connect();
  const readLine = lineReader(socket);
  socket.write(JSON.stringify({
    type: 'hello',
    pid: process.pid,
    nonce,
    exe: process.execPath,
    argv: process.argv,
    cwd: process.cwd(),
  }) + '\n');
  const ack = JSON.parse(await readLine());
  socket.write(JSON.stringify({ type: 'echo', payload: 'ping-' + nonce }) + '\n');
  const echo = JSON.parse(await readLine());
  socket.end();
  await new Promise((resolve) => socket.once('close', resolve));
  return { ack, echo };
}

async function scenarioIdle() {
  const socket = await connect();
  const readLine = lineReader(socket);
  socket.write(JSON.stringify({ type: 'idle', pid: process.pid, nonce }) + '\n');
  const ack = JSON.parse(await readLine());
  let result;
  try {
    result = JSON.parse(await readLine());
  } catch (err) {
    result = { readError: String(err && err.message || err) };
  }
  socket.end();
  return { ack, result };
}

async function scenarioWaitClose() {
  const socket = await connect();
  const readLine = lineReader(socket);
  socket.write(JSON.stringify({ type: 'wait-close', pid: process.pid, nonce }) + '\n');
  const ack = JSON.parse(await readLine());
  let ended = false;
  let error = null;
  socket.on('end', () => { ended = true; });
  socket.on('error', (err) => { error = err.code || err.message; });
  await new Promise((resolve) => setTimeout(resolve, 1200));
  return { ack, ended, error, destroyed: socket.destroyed };
}

(async () => {
  const results = {};
  try { results.hello = await scenarioHello(); } catch (err) { results.hello = { error: String(err && err.stack || err) }; }
  try { results.idle = await scenarioIdle(); } catch (err) { results.idle = { error: String(err && err.stack || err) }; }
  try { results.waitClose = await scenarioWaitClose(); } catch (err) { results.waitClose = { error: String(err && err.stack || err) }; }
  process.stdout.write(JSON.stringify({ nodePid: process.pid, pipePath, results }, null, 2) + '\n');
})().catch((err) => {
  process.stderr.write(String(err && err.stack || err) + '\n');
  process.exitCode = 1;
});
