const { spawn } = require('node:child_process');
const { statSync } = require('node:fs');
const { createInterface } = require('node:readline');
const { before, beforeEach, after, test } = require('node:test');
const { consoleBinary } = require('./console-binary.cjs');

const STARTUP_TIMEOUT_MS = 15000;
const STDERR_BYTES = 4096;
const STDERR_LINES = 8;
const running = new Set();
const testScopes = new WeakMap();
const fileFixtures = [];

process.once('exit', () => {
  for (const child of running) child.kill('SIGKILL');
});

// A test's own after-hook error is hidden when the test already failed. Keep
// the fixture report at file scope so the original failure cannot hide it.
after(async t => {
  await Promise.all(fileFixtures.map(fixture => fixture.close()));
  const filtered = [];
  for (const fixture of fileFixtures.filter(fixture => fixture.failure)) {
    // The affected-tests summary caps each error block independently.
    const report = fixture.report();
    let reported = false;
    await t.test('lost Console fixture', () => {
      reported = true;
      throw new Error(report);
    });
    if (!reported) filtered.push(report);
  }
  // A test-name filter can skip the diagnostics subtest but cannot hide a
  // fixture failure or turn the file green.
  if (filtered.length) throw new Error(filtered.join('\n\n'));
});

class FixtureUnavailable extends Error {}

function launch({ env, signIn = false }) {
  const binary = consoleBinary();
  const { dev, ino, size, mtimeMs } = statSync(binary, { bigint: true });
  const identity = `device=${dev} inode=${ino} size=${size} mtimeMs=${mtimeMs}`;
  const args = signIn ? ['console'] : ['console', '--no-sign-in'];
  const child = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
  running.add(child);
  let origin, current, failure, stopping, exitCode, exitSignal;
  let stderr = Buffer.alloc(0);
  const recordFailure = reason => { failure ??= reason; };
  const closed = new Promise(resolve => child.once('close', resolve));
  child.once('exit', (code, signal) => {
    running.delete(child);
    if (!stopping || (signal !== 'SIGTERM' && signal !== 'SIGKILL')) {
      recordFailure('exited unexpectedly');
      exitCode = code;
      exitSignal = signal;
    }
  });
  // Forward stderr as an inherited stream would, and keep a tail for reports.
  child.stderr.on('data', chunk => {
    process.stderr.write(chunk);
    stderr = Buffer.concat([stderr, chunk]).subarray(-STDERR_BYTES);
  });
  const lines = createInterface({ input: child.stdout });
  const ready = new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      recordFailure(`did not announce its address within ${STARTUP_TIMEOUT_MS} ms`);
      reject(new FixtureUnavailable());
    }, STARTUP_TIMEOUT_MS);
    lines.on('line', line => {
      if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(line)) return;
      current = line;
      if (!origin) {
        origin = current;
        clearTimeout(timer);
        resolve();
      } else if (current !== origin && !stopping) {
        recordFailure('announced a different address');
      }
    });
    child.once('error', error => {
      recordFailure(`could not start: ${error.message}`);
    });
    closed.then(() => {
      running.delete(child);
      clearTimeout(timer);
      lines.close();
      reject(new FixtureUnavailable());
    });
  });

  async function close() {
    if (!stopping && running.has(child)) {
      stopping = child.kill('SIGTERM');
      const timer = setTimeout(() => child.kill('SIGKILL'), 5000);
      try { await closed; } finally { clearTimeout(timer); }
    } else {
      await closed;
    }
  }

  return {
    ready,
    close,
    get origin() { return origin; },
    get pid() { return child.pid; },
    get failure() { return failure; },
    report() {
      const tail = stderr.toString('utf8').trimEnd().split('\n').slice(-STDERR_LINES).join('\n');
      return [
        `Console fixture failure (PID ${child.pid ?? 'unavailable'}): ${failure}`,
        `Exit code: ${exitCode ?? 'none'}; signal: ${exitSignal ?? 'none'}`,
        `First address: ${origin ?? 'none'}; current address: ${current ?? 'none'}`,
        `Binary: ${binary} (${identity})`,
        `Stderr tail:\n${tail || '(empty)'}`,
      ].join('\n');
    },
  };
}

function fixtureScope(registerAfter) {
  const fixtures = [];
  const failed = () => fixtures.find(fixture => fixture.failure);
  registerAfter(() => Promise.all(fixtures.map(fixture => fixture.close())));
  return {
    failed,
    async startConsole(options) {
      const fixture = launch(options);
      fixtures.push(fixture);
      fileFixtures.push(fixture);
      try { await fixture.ready; }
      catch (error) {
        await fixture.close();
        throw error;
      }
      return { origin: fixture.origin, pid: fixture.pid, close: fixture.close };
    },
  };
}

// Tests that own their fixtures use the TestContext's lifetime.
function testFixtures(t) {
  if (!testScopes.has(t)) testScopes.set(t, fixtureScope(t.after.bind(t)));
  return testScopes.get(t);
}

// All tests registered with this scope depend on its shared fixtures.
function consoleTests() {
  const { failed, startConsole } = fixtureScope(after);
  return {
    startConsole,
    before: callback => before(async () => {
      try { await callback(); }
      catch (error) { if (!(error instanceof FixtureUnavailable)) throw error; }
    }),
    beforeEach: callback => beforeEach(async () => {
      if (!failed()) await callback();
    }),
    test(...args) {
      const callback = args.pop();
      return test(...args, async t => {
        const skip = fixture => t.skip(`see Console fixture failure for PID ${fixture.pid ?? 'unavailable'}`);
        if (failed()) return skip(failed());
        try {
          await callback(t);
        } catch (error) {
          const fixture = failed();
          if (fixture && /ECONNREFUSED|ERR_CONNECTION_REFUSED/.test(error.message)) return skip(fixture);
          throw error;
        }
      });
    },
  };
}

module.exports = { consoleTests, testFixtures };
