const { test } = require('node:test');
const assert = require('node:assert/strict');
const { execFile } = require('node:child_process');
const { constants, globSync } = require('node:fs');
const { chmod, copyFile, mkdtemp, readdir, readFile, rm } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { promisify } = require('node:util');
const { buildBinary, SNAPSHOT_ENV } = require('./console-binary.cjs');

const run = promisify(execFile);

function probe(file, source, directory, extraEnv = {}) {
  return run(process.execPath, ['--test', join(__dirname, 'fixtures', file)], {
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
  assert.match(output, /ok \d+ - a fixture keeps serving its first address after the build is replaced\n/, output);
  assert.match(output, /^# fail 1$/m, output);
  for (const line of output.split('\n').filter(line => line.startsWith('# control') || line.startsWith('# a fresh page'))) {
    t.diagnostic(line.slice(2));
  }
  assert.deepEqual(await readdir(directory), ['thirdshift']);
});

for (const scenario of ['kill', 'move']) {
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
    assert.equal([...output.matchAll(/Console fixture failure \(PID \d+\):/g)].length, 1, output);
    const addresses = output.match(/First address: (http:\/\/127\.0\.0\.1:\d+); current address: (http:\/\/127\.0\.0\.1:\d+)/);
    assert.ok(addresses, output);
    if (scenario === 'kill') {
      assert.equal(addresses[1], addresses[2]);
      assert.match(output, /exited unexpectedly\n\s+Exit code: none; signal: SIGKILL/);
    } else {
      assert.notEqual(addresses[1], addresses[2]);
      assert.match(output, /announced a different address\n\s+Exit code: none; signal: none/);
    }
    assert.match(output, /Binary: .*\/thirdshift-console-binary-[^/]+\/thirdshift \(device=\d+ inode=\d+ size=\d+ mtimeMs=\d+\)/);
    assert.match(output, /Stderr tail:[\s\S]*fixture stderr sentinel/);
    assert.doesNotMatch(output, /discard this old stderr line|x{4097}|ECONNREFUSED|lost fixture was used/);
    assert.match(output, /ok \d+ - first later fixture test # SKIP see Console fixture failure for PID \d+/);
    assert.match(output, /ok \d+ - second later fixture test # SKIP see Console fixture failure for PID \d+/);
    assert.match(output, /ok \d+ - independent test still runs\n/);
    assert.deepEqual(await readdir(directory), ['fake-console']);
  });
}

test('only the fixture helper and restart control launch a Console', async () => {
  const exceptions = ['console-fixture.cjs', 'fixtures/rebuild.cjs'];
  const files = globSync('**/*.cjs', { cwd: __dirname }).filter(file => !exceptions.includes(file));
  // Detect both direct calls and a launch argument array assigned separately.
  // CLI subcommands such as console token and console theme are still allowed.
  const serverArgs = /\[\s*(['"`])console\1\s*(?:,\s*['"`]--|,?\s*\])/;
  for (const file of files) {
    assert.doesNotMatch(await readFile(join(__dirname, file), 'utf8'), serverArgs,
      `${file} should start its Console through console-fixture.cjs`);
  }
});
