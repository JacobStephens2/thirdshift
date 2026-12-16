const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { chmod, mkdtemp, mkdir, writeFile, rm } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const { join, resolve } = require('node:path');
const { createInterface } = require('node:readline');
const { chromium } = require('./playwright.cjs');

let home, server, exited, browser, origin, lastTick;
const entry = '0 * * * * thirdshift steward';

// The local time `minutes` ago, as `last-tick` holds it.
function localTime(minutes) {
  const at = new Date(Date.now() - minutes * 60 * 1000);
  const two = value => String(value).padStart(2, '0');
  return `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())} ` +
    `${two(at.getHours())}:${two(at.getMinutes())}:${two(at.getSeconds())}`;
}

before(async () => {
  home = await mkdtemp(join(tmpdir(), 'thirdshift-steward-missed-'));
  await mkdir(join(home, '.thirdshift/fleet'), { recursive: true });
  await mkdir(join(home, '.thirdshift/logs/_machine'), { recursive: true });
  await mkdir(join(home, 'bin'));
  await writeFile(join(home, '.thirdshift/config.toml'), '[console]\nport = 0\n');
  // An hourly steward whose last tick completed three hours and five minutes ago.
  lastTick = localTime(3 * 60 + 5);
  await writeFile(join(home, '.thirdshift/fleet/last-tick'), `${lastTick}\n`);
  await writeFile(join(home, '.thirdshift/logs/_machine/steward-entries.json'), JSON.stringify({
    entries: [entry],
    seen: { at: new Date(Date.now() - 24 * 3600 * 1000).toISOString(), suspended_seconds: 0 },
  }));
  await writeFile(join(home, 'crontab'), `${entry}\n`);
  await writeFile(join(home, 'bin/crontab'), '#!/bin/sh\n[ "$1" = -l ] || exit 99\ncat "$HOME/crontab"\n');
  await chmod(join(home, 'bin/crontab'), 0o755);
  server = spawn(process.env.THIRDSHIFT_BINARY ?? resolve(__dirname, '../../target/debug/thirdshift'),
    ['console', '--no-sign-in'], {
      env: {
        ...process.env, HOME: home, PATH: `${join(home, 'bin')}:${process.env.PATH}`,
        // A machine up for two days that never slept.
        THIRDSHIFT_TEST_BOOTED_AT: new Date(Date.now() - 2 * 24 * 3600 * 1000).toISOString(),
        THIRDSHIFT_TEST_SUSPENDED_SECONDS: '0',
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
  exited = once(server, 'exit');
  const lines = createInterface({ input: server.stdout });
  try { [origin] = await once(lines, 'line', { signal: AbortSignal.timeout(15000) }); }
  finally { lines.close(); }
  browser = await chromium.launch({ headless: true });
});

after(async () => {
  await browser?.close();
  if (server?.exitCode === null) server.kill();
  if (exited) await exited;
  if (home) await rm(home, { recursive: true, force: true });
});

test('a steward three ticks behind is readable and copyable in Needs you on desktop and phone', async t => {
  const summary = `No steward tick has completed since ${lastTick} · schedule 0 * * * *`;
  for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
    for (const javaScriptEnabled of [true, false]) {
      const context = await browser.newContext({ viewport, javaScriptEnabled });
      t.after(() => context.close());
      const page = await context.newPage();
      await page.goto(`${origin}/?section=needs-you`);
      const row = page.locator('#inbox [data-group="needs you"] .command[data-state="Missed ticks"]');
      await row.waitFor({ state: 'visible' });
      assert.equal(await row.locator('.state').textContent(), 'Missed ticks');
      assert.equal(await row.locator('.command-kind').textContent(), 'Steward tick');
      assert.equal(await row.locator('.now').textContent(), summary);
      assert.match(await row.locator('.age').textContent(), /^Last tick 3 hr \d+ min ago$/);
      assert.equal(await row.locator('.peek-link').count(), 0, 'no Command to show');
      assert.equal(await row.getByRole('button', { name: 'Dismiss' }).count(), 0);
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'horizontal overflow');
      if (javaScriptEnabled) {
        await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
        await row.getByRole('button', { name: 'Copy', exact: true }).click();
        await row.getByRole('status').filter({ hasText: /^Copied\.$/ }).waitFor();
        const copied = await page.evaluate(() => navigator.clipboard.readText());
        assert.match(copied, /^thirdshift · Needs you\nMachine: /);
        assert.ok(copied.includes(summary), copied);
        assert.doesNotMatch(copied, /thirdshift show /);
      }
      await context.close();
    }
  }
});
