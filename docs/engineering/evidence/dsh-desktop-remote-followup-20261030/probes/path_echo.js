const path = require('node:path');
process.stdout.write(JSON.stringify({
  cwd: process.cwd(),
  argv: process.argv,
  argvResolved: process.argv.map((v) => path.resolve(v)),
  env: {
    DSH_HOME: process.env.DSH_HOME ?? null,
    TUVIS_HOME: process.env.TUVIS_HOME ?? null,
    DSH_AGENTS_HOME: process.env.DSH_AGENTS_HOME ?? null,
  },
  platform: process.platform,
}, null, 2) + '\n');
