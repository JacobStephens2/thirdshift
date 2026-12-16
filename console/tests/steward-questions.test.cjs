const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { mkdtemp, mkdir, writeFile, rm } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const { join, resolve } = require('node:path');
const { createInterface } = require('node:readline');
const { chromium } = require('./playwright.cjs');
const { replaceRecord } = require('./records.cjs');

let home, server, exited, browser, origin;
const id = 'pause-sandbox-crons';
const question = 'Pause the <b>sandbox</b> crons?\nThey failed on the last three ticks.';
const command = "crontab -l | grep -v '<sandbox>' | crontab -";

before(async () => {
  home = await mkdtemp(join(tmpdir(), 'thirdshift-steward-questions-'));
  const machine = join(home, '.thirdshift/logs/_machine');
  await mkdir(machine, { recursive: true });
  await mkdir(join(home, '.thirdshift/fleet'), { recursive: true });
  await writeFile(join(home, '.thirdshift/config.toml'), '[console]\nport = 0\n');
  await writeFile(join(machine, 'steward-questions.json'), JSON.stringify({
    questions: [
      { id, question, command, asked_at: new Date(Date.now() - 2 * 3600 * 1000).toISOString() },
      { id: 'confirm-fleet-md', question: 'Is fleet.md right?', command: null,
        asked_at: new Date(Date.now() - 3600 * 1000).toISOString() },
    ],
    proposals: [],
  }));
  server = spawn(process.env.THIRDSHIFT_BINARY ?? resolve(__dirname, '../../target/debug/thirdshift'),
    ['console', '--no-sign-in'], { env: { ...process.env, HOME: home }, stdio: ['ignore', 'pipe', 'pipe'] });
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

const waitingRow = (page, which = id) =>
  page.locator(`#inbox [data-group="needs you"] .command[data-state="Question"][data-command="steward-question:${which}"]`);

test('an open Steward question is readable and copyable on desktop and phone without a Command record', async t => {
  for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
    for (const javaScriptEnabled of [true, false]) {
      const context = await browser.newContext({ viewport, javaScriptEnabled });
      t.after(() => context.close());
      const page = await context.newPage();
      await page.goto(`${origin}/?section=needs-you`);
      const row = waitingRow(page);
      await row.waitFor({ state: 'visible' });
      assert.equal(await row.locator('.issue-title').textContent(), id);
      assert.equal(await row.locator(':scope > .now').textContent(), question);
      assert.equal(await row.locator('b').count(), 0, 'question text is escaped');
      assert.match(await row.locator('.age').textContent(), /Open for 2 hr/);
      assert.equal(await row.locator('.peek-cli code').textContent(), command);
      assert.equal(await row.locator('.peek-link').count(), 0);
      assert.equal(await waitingRow(page, 'confirm-fleet-md').locator('.peek-cli').count(), 0);
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'horizontal overflow');
      if (javaScriptEnabled) {
        await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
        await row.getByRole('button', { name: 'Copy proposed command' }).click();
        await row.getByRole('status').filter({ hasText: /^CLI copied\.$/ }).waitFor();
        assert.equal(await page.evaluate(() => navigator.clipboard.readText()), command);
        await row.getByRole('button', { name: 'Copy', exact: true }).click();
        await row.getByRole('status').filter({ hasText: /^Copied\.$/ }).waitFor();
        const contextText = await page.evaluate(() => navigator.clipboard.readText());
        assert.match(contextText, /^thirdshift · Needs you\n/);
        for (const fact of [id, 'Pause the <b>sandbox</b> crons?', 'open.md', command]) {
          assert.ok(contextText.includes(fact), fact);
        }
        assert.doesNotMatch(contextText, /^thirdshift show /m);
      }
      await context.close();
    }
  }
});

test('Dismiss and Undo move a Steward question between Needs you and Resolved', async t => {
  const page = await browser.newPage();
  t.after(() => page.close());
  await page.goto(`${origin}/?section=needs-you`);
  const waiting = waitingRow(page);
  await waiting.getByRole('button', { name: 'Dismiss', exact: true }).click();
  await waiting.waitFor({ state: 'detached' });
  await page.goto(`${origin}/?section=resolved`);
  const resolved = page.locator(`#inbox [data-group="resolved"] .command[data-command="steward-question:${id}"]`);
  await resolved.getByRole('button', { name: 'Copy proposed command', exact: true }).waitFor();
  await resolved.getByRole('button', { name: 'Undo', exact: true }).click();
  await resolved.waitFor({ state: 'detached' });
  await page.goto(`${origin}/?section=needs-you`);
  await waiting.waitFor({ state: 'visible' });
});

test('an answer under its heading in open.md takes the row out of an open Console without reload', async t => {
  const path = join(home, '.thirdshift/fleet/open.md');
  const page = await browser.newPage();
  t.after(async () => { await page.close(); await replaceRecord(path, '# Open threads\n'); });
  await page.goto(`${origin}/?section=needs-you`);
  const row = waitingRow(page, 'confirm-fleet-md');
  await row.waitFor({ state: 'visible' });
  await replaceRecord(path, '# Open threads\n\n## confirm-fleet-md\n\nIs fleet.md right?\n\nAnswer: yes.\n');
  await row.waitFor({ state: 'detached', timeout: 20000 });
  await waitingRow(page).waitFor({ state: 'visible' });
});
