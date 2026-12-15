const { test } = require('node:test');
const assert = require('node:assert/strict');
const { execFile } = require('node:child_process');
const { constants } = require('node:fs');
const { chmod, copyFile, mkdtemp, readdir, readFile, rm } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const { dirname, join } = require('node:path');
const { promisify } = require('node:util');
const { buildBinary, SNAPSHOT_ENV } = require('./console-binary.cjs');

const run = promisify(execFile);

function probe(file, source, directory, extraEnv = {}) {
  return run(process.execPath, ['--test', '--test-reporter=tap', join(__dirname, 'fixtures', file)], {
    env: { ...process.env, ...extraEnv, NODE_TEST_CONTEXT: undefined, [SNAPSHOT_ENV]: undefined,
      THIRDSHIFT_BINARY: source, TMPDIR: directory },
    timeout: 45000,
  });
}

test('replacing the build leaves the fixture on its first address', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'thirdshift-rebuild-test-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const source = join(directory, 'thirdshift');
  await copyFile(buildBinary(), source, constants.COPYFILE_FICLONE);
  let output;
  await assert.rejects(probe('rebuild.cjs', source, directory), error => {
    assert.equal(error.code, 1);
    output = error.stdout;
    return true;
  });
  assert.match(output, /not ok \d+ - a locator wait fails on its own/, output);
  assert.match(output, /locator.waitFor: Timeout 5000ms exceeded/, output);
  assert.match(output, /^ok \d+ - a fixture keeps serving its first address after the build is replaced$/m, output);
  assert.match(output, /^# fail 1$/m, output);
  for (const line of output.split('\n').filter(line => line.startsWith('# control') || line.startsWith('# a fresh page'))) {
    t.diagnostic(line.slice(2));
  }
  assert.deepEqual(await readdir(directory), ['thirdshift']);
});

for (const [scenario, count] of [['kill', 1], ['move', 1], ['kill-three', 3]]) {
  test(`a Console fixture that loses its address (${scenario}) reports once and skips dependent tests`, async t => {
    const directory = await mkdtemp(join(tmpdir(), 'thirdshift-lost-console-'));
    t.after(() => rm(directory, { recursive: true, force: true }));
    const source = join(directory, 'fake-console');
    await copyFile(join(__dirname, 'fixtures/fake-console.cjs'), source);
    await chmod(source, 0o700);
    let output;
    await assert.rejects(probe('lost-console.cjs', source, directory, { FIXTURE_SCENARIO: scenario }), error => {
      assert.equal(error.code, 1);
      output = error.stdout;
      return true;
    });
    assert.equal([...output.matchAll(/Console fixture failure \(PID \d+\):/g)].length, count, output);
    assert.equal([...output.matchAll(/^not ok \d+ - lost Console fixture$/gm)].length, count, output);
    const addresses = [...output.matchAll(/First address: (http:\/\/127\.0\.0\.1:\d+); current address: (http:\/\/127\.0\.0\.1:\d+)/g)];
    assert.equal(addresses.length, count, output);
    for (const [, first, current] of addresses) {
      if (scenario === 'move') assert.notEqual(current, first);
      else assert.equal(current, first);
    }
    assert.match(output, scenario === 'move'
      ? /announced a different address\n\s+Exit code: none; signal: none/
      : /exited unexpectedly\n\s+Exit code: none; signal: SIGKILL/);
    assert.match(output, /Binary: .*\/thirdshift-console-binary-[^/]+\/thirdshift \(device=\d+ inode=\d+ size=\d+ mtimeMs=\d+\)/);
    assert.match(output, /Stderr tail:[\s\S]*fixture stderr sentinel/);
    assert.doesNotMatch(output, /ECONNREFUSED|lost fixture was used/);
    // The fixture's stderr is forwarded live; only the report's tail is bounded.
    assert.match(output, /^# fixture stderr sentinel$/m);
    const reports = output.slice(output.indexOf('Console fixture failure (PID'));
    assert.doesNotMatch(reports, /discard this old stderr line|x{4097}/);
    assert.match(output, /ok \d+ - first later fixture test # SKIP see Console fixture failure for PID \d+/);
    assert.match(output, /ok \d+ - second later fixture test # SKIP see Console fixture failure for PID \d+/);
    assert.match(output, /ok \d+ - independent test still runs\n/);
    assert.deepEqual(await readdir(directory), ['fake-console']);
  });
}

test('a running fixture forwards its stderr to the test output', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'thirdshift-console-stderr-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const source = join(directory, 'fake-console');
  await copyFile(join(__dirname, 'fixtures/fake-console.cjs'), source);
  await chmod(source, 0o700);
  const { stdout, stderr } = await probe('console-stderr.cjs', source, directory);
  assert.match(stdout + stderr, /fixture stderr sentinel/);
  assert.doesNotMatch(stdout, /Console fixture failure/);
});

test('a standalone snapshot stays in the starting TMPDIR', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'thirdshift-snapshot-parent-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const later = join(directory, 'later');
  // A test may point TMPDIR elsewhere before its first fixture, then remove it.
  const script = `const { consoleBinary } = require(${JSON.stringify(join(__dirname, 'console-binary.cjs'))});
process.env.TMPDIR = ${JSON.stringify(later)};
console.log(consoleBinary());`;
  const { stdout } = await run(process.execPath, ['-e', script], {
    env: { ...process.env, NODE_TEST_CONTEXT: undefined, [SNAPSHOT_ENV]: undefined,
      THIRDSHIFT_BINARY: join(__dirname, 'fixtures/fake-console.cjs'), TMPDIR: directory },
    timeout: 15000,
  });
  assert.match(stdout.trim(), /\/thirdshift-console-binary-[^/]+\/thirdshift$/);
  assert.equal(dirname(dirname(stdout.trim())), directory);
  assert.deepEqual(await readdir(directory), []);
});

test('an interrupt during the binary copy removes the snapshot', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'thirdshift-interrupt-copy-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const preload = join(__dirname, 'fixtures/interrupt-copy.cjs');
  const env = { ...process.env, NODE_TEST_CONTEXT: undefined, [SNAPSHOT_ENV]: undefined,
    THIRDSHIFT_BINARY: preload, TMPDIR: directory };
  const standalone = `require(${JSON.stringify(join(__dirname, 'console-binary.cjs'))}).consoleBinary(); setInterval(() => {}, 1000)`;
  for (const args of [[join(__dirname, '../test.cjs'), '--test-name-pattern=^$'], ['-e', standalone]]) {
    await assert.rejects(run(process.execPath, ['--require', preload, ...args], { env, timeout: 15000 }),
      { code: 143 });
    assert.deepEqual(await readdir(directory), []);
  }
});

// Detect direct calls, a launch argument array assigned separately or spread,
// and reproduction scripts other than checked `.cjs` modules, which can
// launch their own Console. CLI subcommands such as console token are allowed.
const serverArgs = /\[\s*(['"`])console\1\s*(?:,\s*(?:['"`]--|\.\.\.)|,?\s*\])/;
const reproduction = /\breproductions\b(?!\/[\w.-]+\.cjs\b)/;
const launchesConsole = source => serverArgs.test(source) || reproduction.test(source);

test('the launch check recognises each way a test can start a Console', () => {
  for (const source of [
    "spawn(binary, ['console', '--no-sign-in'])",
    'const args = ["console"];',
    'spawn(binary, [`console`, ...flags])',
    "execFileSync('python3', [resolve(__dirname, '../reproductions', file)])",
    "execFileSync('python3', [join(__dirname, '../reproductions/remote-preview-budget.py')])",
  ]) assert.ok(launchesConsole(source), source);
  for (const source of [
    "cli(home, ['console', 'token', 'create', 'caller'])",
    "require('../reproductions/span-tree-review.cjs')",
  ]) assert.ok(!launchesConsole(source), source);
});

test('only the fixture helper and restart control launch a Console', async () => {
  // This file holds the check and its launch samples.
  const exceptions = ['console-fixture.cjs', 'console-fixture.test.cjs', 'fixtures/rebuild.cjs'];
  const files = (await readdir(__dirname, { recursive: true }))
    .filter(file => file.endsWith('.cjs') && !exceptions.includes(file));
  files.push(...(await readdir(join(__dirname, '../reproductions')))
    .filter(file => file.endsWith('.cjs')).map(file => `../reproductions/${file}`));
  for (const file of files) {
    assert.ok(!launchesConsole(await readFile(join(__dirname, file), 'utf8')),
      `${file} should start its Console through console-fixture.cjs`);
  }
});
