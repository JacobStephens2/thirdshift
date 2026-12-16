const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { readdirSync } = require('node:fs');
const { constants: { signals } } = require('node:os');
const { snapshotBinary, SNAPSHOT_ENV } = require('./tests/console-binary.cjs');

async function main() {
  const handlers = new Map();
  let runner, snapshot, interrupted, escalation;
  // Each worker and its fixture share the runner's process group. Forward
  // interrupts to the whole group so cleanup is also safe during a test.
  const signalGroup = signal => {
    if (!runner?.pid) return;
    try { process.kill(-runner.pid, signal); }
    catch (error) { if (error.code !== 'ESRCH') throw error; }
  };
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
    const handler = () => {
      if (interrupted) return signalGroup('SIGKILL');
      interrupted = signal;
      signalGroup(signal);
      escalation = setTimeout(() => signalGroup('SIGKILL'), 5000);
    };
    handlers.set(signal, handler);
    process.on(signal, handler);
  }
  try {
    snapshot = snapshotBinary();
    const args = process.argv.slice(2);
    const tests = readdirSync(`${__dirname}/tests`).filter(file => file.endsWith('.test.cjs'))
      .sort().map(file => `tests/${file}`);
    runner = spawn(process.execPath, ['--test', ...args, ...tests], {
      cwd: __dirname,
      env: { ...process.env, [SNAPSHOT_ENV]: snapshot.path },
      stdio: 'inherit',
      detached: true,
    });
    const [code, signal] = await once(runner, 'close');
    const endedBy = interrupted ?? signal;
    if (endedBy) signalGroup('SIGKILL');
    process.exitCode = endedBy ? 128 + signals[endedBy] : code;
  } finally {
    clearTimeout(escalation);
    for (const [signal, handler] of handlers) process.off(signal, handler);
    snapshot?.dispose();
  }
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
