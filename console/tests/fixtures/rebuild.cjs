const { after } = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { copyFile, mkdir, rename, writeFile } = require('node:fs/promises');
const { join } = require('node:path');
const { createInterface } = require('node:readline');
const { setTimeout: delay } = require('node:timers/promises');
const { startFixture } = require('../start-fixture.cjs');
const { consoleTests } = require('../console-fixture.cjs');

const consoles = consoleTests();
const { before, test } = consoles;
let fixture;
before(async () => { fixture = await startFixture(consoles); });
after(() => fixture?.close());

test('a locator wait fails on its own', async t => {
  const page = await fixture.browser.newPage();
  t.after(() => page.context().close());
  assert.equal((await page.goto(fixture.origin)).status(), 200);
  await page.locator('#missing-fixture-locator').waitFor();
});

test('a fixture keeps serving its first address after the build is replaced', async t => {
  const source = process.env.THIRDSHIFT_BINARY;
  const later = await fixture.browser.newPage();
  assert.equal((await later.goto(fixture.origin)).status(), 200);
  await later.context().close();
  t.diagnostic('a fresh page still reached the fixture after the locator timeout');

  // The control runs directly from the build, as a Console restart test would.
  // Wait for its second listener to prove the replacement was observed.
  const controlHome = join(fixture.home, 'restart-control');
  await mkdir(join(controlHome, '.thirdshift'), { recursive: true });
  await writeFile(join(controlHome, '.thirdshift/config.toml'), '[console]\nport = 0\n');
  const control = spawn(source, ['console', '--no-sign-in'], {
    env: { ...process.env, HOME: controlHome },
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  const closed = once(control, 'close');
  const lines = createInterface({ input: control.stdout });
  t.after(async () => {
    control.kill();
    await closed;
    lines.close();
  });
  const first = await once(lines, 'line', { signal: AbortSignal.timeout(15000) });
  const second = once(lines, 'line', { signal: AbortSignal.timeout(15000) });
  // Attach the rejection handler before the copy so setup failures stay local.
  second.catch(() => {});
  await copyFile(source, `${source}.new`);
  await rename(`${source}.new`, source);
  const [current] = await second;
  assert.notEqual(current, first[0]);
  t.diagnostic(`control pid ${control.pid} rebound from ${first[0]} to ${current}`);
  // The two processes have independent watchers. Give the fixture's watcher
  // time to receive the same event while repeatedly checking the saved URL.
  const deadline = Date.now() + 3000;
  const next = await fixture.browser.newPage();
  do {
    assert.equal((await next.goto(fixture.origin)).status(), 200);
    await delay(100);
  } while (Date.now() < deadline);
});
