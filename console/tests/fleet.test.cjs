const { test } = require('node:test');
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const { mkdtemp, mkdir, writeFile, readFile, readdir, rm } = require('node:fs/promises');
const { tmpdir, hostname } = require('node:os');
const { join } = require('node:path');
const { testFixtures } = require('./console-fixture.cjs');
const { consoleBinary } = require('./console-binary.cjs');
const { chromium, keepInboxSubscribed } = require('./playwright.cjs');
const { replaceRecord } = require('./records.cjs');
const { createServer } = require('node:http');

async function waitUntil(check, label) {
  const deadline = Date.now() + 15000;
  while (!await check()) {
    assert.ok(Date.now() < deadline, label);
    await new Promise(resolve => setTimeout(resolve, 25));
  }
}
async function files(root) {
  const result = {};
  for (const entry of await readdir(root, { withFileTypes: true })) {
    const path = join(root, entry.name);
    if (entry.isDirectory()) Object.assign(result, await files(path));
    else result[path] = await readFile(path, 'utf8');
  }
  return result;
}

const machine = 'remote-workstation-with-a-long-name';
const fixtureEmails = ['actor@example.test', 'viewer@example.test'];

async function seedAccounts(config, emails) {
  // Fixture hash for "browser test password".
  const password_hash = '$argon2id$v=19$m=19456,t=2,p=1$Yd89fw8Yx3I9TbhuY+Y/cQ$NhL+Lqg2T9nXrlM8NKBaQ3dpVpRWjRsyYbeNkQS8Q7s';
  const accounts = Object.fromEntries(emails.map(email => [email, { password_hash, sessions: {} }]));
  await writeFile(join(config, 'console-accounts.json'), JSON.stringify(accounts), { mode: 0o600 });
}

async function signIn(browser, origin, email) {
  const context = await browser.newContext();
  const page = await context.newPage();
  await page.goto(origin);
  await page.getByLabel('Email').fill(email);
  await page.getByLabel('Password', { exact: true }).fill('browser test password');
  await Promise.all([
    page.waitForURL(`${origin}/`),
    page.getByRole('button', { name: 'Sign in', exact: true }).click(),
  ]);
  return page;
}

async function fleetPair(t, interval, stale, emails = [], hostPath = process.env.PATH) {
  const root = await mkdtemp(join(tmpdir(), 'thirdshift-fleet-inbox-'));
  const children = [];
  let browser;
  t.after(async () => {
    await browser?.close();
    await Promise.all(children.map(child => child.close()));
    await rm(root, { recursive: true, force: true });
  });
  const homes = ['caller', 'remote'].map(name => join(root, name));
  for (const [index, home] of homes.entries()) {
    const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
    await mkdir(dir, { recursive: true });
    const scopes = emails.length && index === 1 ? `address_scopes = { "${emails[1]}" = ["read"] }\n` : '';
    await writeFile(join(home, '.thirdshift/config.toml'),
      `[console]\nport = 0\nallowed_emails = ${JSON.stringify(emails)}\n${scopes}`);
    if (emails.length) await seedAccounts(join(home, '.thirdshift'), emails);
    // An empty crontab of its own, so a host steward is never first seen and recorded here.
    await mkdir(join(home, 'bin'));
    await writeFile(join(home, 'crontab'), '');
    await writeFile(join(home, 'bin/crontab'), '#!/bin/sh\n[ "$1" = -l ] || exit 99\ncat "$HOME/crontab"\n', { mode: 0o755 });
    const now = new Date().toISOString();
    await writeFile(join(dir, '1-fixture.command.json'), JSON.stringify({
      version: 1, kind: 'Run', name: 'fixture', repository: 'acme/widgets', hostname: 'fixture',
      issue: null, process_id: 0, process_start: 'gone', harness: 'codex',
      started_at: now, ended_at: now, stages: [], session_log: null,
      outcome: 'failed', cause: index ? 'Remote fixture needs your attention' : 'Local fixture needs your attention',
      tickets: index ? ['merged', 'waiting'].map((state, i) => ({
        issue: { number: 10 + i, url: `https://github.com/acme/widgets/issues/${10 + i}`, title: `Ticket ${i}` },
        state, blockers: [],
      })) : [],
    }));
  }
  const env = home => ({ ...process.env, HOME: home, PATH: `${join(home, 'bin')}:${hostPath}` });
  const cli = (home, args, input) => execFileSync(consoleBinary(), args, { env: env(home), input, encoding: 'utf8' });
  async function start(home) {
    const child = await testFixtures(t).startConsole({
      env: { ...env(home), THIRDSHIFT_FLEET_INTERVAL_MS: interval, THIRDSHIFT_FLEET_STALE_MS: stale },
      signIn: emails.length > 0,
    });
    children.push(child);
    return child;
  }
  const remote = await start(homes[1]);
  const token = cli(homes[1], ['console', 'token', 'create', 'caller', '--scopes', 'read,act']).trim();
  cli(homes[0], ['console', 'fleet', 'add', machine, remote.origin], `${token}\n`);
  const caller = await start(homes[0]);
  const before = await files(homes[0]);
  browser = await chromium.launch({ headless: true });
  return { homes, cli, remote, caller, before, browser };
}

test('Fleet Inbox keeps a saved Dismissal through a caller refresh before the next poll', async t => {
  const { homes, remote, caller, browser } = await fleetPair(t, '3600000', '60000', fixtureEmails);
  const page = await signIn(browser, caller.origin, fixtureEmails[0]);
  const observer = await signIn(browser, caller.origin, fixtureEmails[1]);
  const remoteRow = `.command[data-machine="${machine}"]`;
  const waiting = `#inbox > [data-group="needs you"] ${remoteRow}`;
  const done = `#inbox > [data-group="done"] ${remoteRow}`;
  const dismiss = page.locator(waiting).getByRole('button', { name: 'Dismiss', exact: true });
  await dismiss.waitFor();
  await observer.locator(waiting).waitFor();
  const saved = page.waitForResponse(response => response.url() === `${caller.origin}/dismiss` &&
    response.request().method() === 'POST');
  await dismiss.click();
  assert.equal((await saved).status(), 200);
  const owner = await signIn(browser, remote.origin, fixtureEmails[0]);
  assert.equal(await owner.locator('#inbox > [data-group="done"] .command').count(), 1);

  const localPath = join(homes[0], '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const local = JSON.parse(await readFile(localPath, 'utf8'));
  local.cause = 'Caller changed before the next Fleet poll';
  await replaceRecord(localPath, JSON.stringify(local));
  for (const viewer of [page, observer]) {
    await viewer.waitForFunction(cause => document.querySelector('#inbox').textContent.includes(cause), local.cause);
    assert.equal(await viewer.locator(waiting).count(), 0, 'a caller refresh must keep the saved remote row out of Needs you');
    await viewer.locator(done).waitFor({ state: 'attached' });
  }

  await page.locator('#dismissal-notices').getByRole('button', { name: 'Undo', exact: true }).click();
  await dismiss.waitFor();
  await observer.locator(waiting).waitFor();
  assert.equal(await observer.locator(waiting).getByRole('button', { name: 'Dismiss', exact: true }).count(), 0);
});

async function fakeFleet(t, serve, emails = []) {
  const home = await mkdtemp(join(tmpdir(), 'thirdshift-fleet-fake-owner-'));
  const config = join(home, '.thirdshift');
  const dir = join(config, 'logs/acme/widgets/commands/issue');
  // The held reads wait for browser subscriptions and renders, even on a busy runner.
  const env = { ...process.env, HOME: home, THIRDSHIFT_FLEET_INTERVAL_MS: '3600000',
    THIRDSHIFT_FLEET_READ_TIMEOUT_MS: '12000' };
  const cli = args => execFileSync(consoleBinary(), args, { env, encoding: 'utf8' });
  const record = join(dir, '1-fixture.command.json');
  await mkdir(dir, { recursive: true });
  const now = new Date().toISOString();
  await writeFile(record, JSON.stringify({
    version: 1, kind: 'Run', name: 'fixture', repository: 'acme/widgets', hostname: 'fixture',
    issue: null, process_id: 0, process_start: 'gone', harness: 'codex',
    started_at: now, ended_at: now, stages: [], session_log: null, outcome: 'failed',
    cause: 'Owning machine failure', tickets: [],
  }));
  await writeFile(join(config, 'config.toml'), '[console]\nport = 0\n');
  const status = () => cli(['status', '--local', '--json']);
  const waiting = status();
  const dismissal = cli(['dismiss', record, '--json']);
  const done = status();
  const undo = cli(['dismiss', record, '--undo', '--json']);
  await rm(record);
  const owner = createServer((request, response) => {
    if (request.url === '/api/v1/whoami') return response.end(JSON.stringify({
      version: 1, api_version: 'v1', hostname: 'owner', thirdshift_version: 'fixture', scopes: ['read', 'act'],
    }));
    serve(request, response, { waiting, dismissal, done, undo });
  });
  let server, browser;
  t.after(async () => {
    await browser?.close();
    await server?.close();
    owner.closeAllConnections();
    await new Promise(resolve => owner.close(resolve));
    await rm(home, { recursive: true, force: true });
  });
  await new Promise(resolve => owner.listen(0, '127.0.0.1', resolve));
  const address = `http://127.0.0.1:${owner.address().port}`;
  await writeFile(join(config, 'config.toml'),
    `[console]\nport = 0\nallowed_emails = ${JSON.stringify(emails)}\nfleet = [{name = "owner", address = "${address}"}]\n`);
  await writeFile(join(config, 'credentials.toml'), '[fleet]\nowner = "fixture"\n', { mode: 0o600 });
  if (emails.length) await seedAccounts(config, emails);
  server = await testFixtures(t).startConsole({ env, signIn: emails.length > 0 });
  browser = await chromium.launch();
  return { browser, origin: server.origin };
}

test('a Fleet poll failure cannot hide the successful owning Inbox read after Undo', { timeout: 20000 }, async t => {
  let dismissed = false;
  let undoSaved = false;
  let releaseHeld;
  const undoRead = Promise.withResolvers();
  const { browser, origin } = await fakeFleet(t, (request, response, { waiting, dismissal, done, undo }) => {
    if (request.url === '/api/v1/dismiss') {
      dismissed = true;
      return response.end(dismissal);
    }
    if (request.url === '/api/v1/dismiss/undo') {
      undoSaved = true;
      return response.end(undo);
    }
    if (request.url.startsWith('/api/v1/status?')) {
      if (!undoSaved) return response.end(dismissed ? done : waiting);
      if (!releaseHeld) {
        releaseHeld = () => response.end(waiting);
        undoRead.resolve();
        return;
      }
      return response.writeHead(503).end();
    }
    return response.writeHead(404).end();
  });
  const page = await browser.newPage();
  await page.goto(origin);
  const row = group => page.locator(`#inbox > [data-group="${group}"] .command[data-machine="owner"]`);
  await row('needs you').getByRole('button', { name: 'Dismiss', exact: true }).click();
  await row('done').waitFor({ state: 'attached' });
  const saved = page.waitForResponse(response => response.url() === `${origin}/dismiss/undo` &&
    response.request().method() === 'POST');
  await page.locator('#dismissal-notices').getByRole('button', { name: 'Undo', exact: true }).click();
  await undoRead.promise;
  // A new subscription starts another poll while the post-Undo read is held.
  await page.evaluate(() => { window.extraInboxSubscription = new EventSource('/events'); });
  await page.getByText('Inbox request returned HTTP 503', { exact: false }).waitFor({ state: 'attached' });
  releaseHeld();
  assert.equal((await saved).status(), 200);
  await row('needs you').getByRole('button', { name: 'Dismiss', exact: true }).waitFor();
});

test('a closed Inbox cannot repopulate its first pre-Dismiss Fleet answer', { timeout: 20000 }, async t => {
  const oldRead = Promise.withResolvers();
  const afterClosePoll = Promise.withResolvers();
  let closed = false;
  let saved = false;
  const { browser, origin } = await fakeFleet(t, (request, response, { waiting, dismissal, done }) => {
    if (request.url === '/api/v1/dismiss') {
      saved = true;
      return response.end(dismissal);
    }
    if (request.url.startsWith('/api/v1/status?')) {
      if (!saved && request.headers['x-thirdshift-person'] === fixtureEmails[1]) {
        oldRead.resolve(() => response.end(waiting));
        return;
      }
      if (closed && !saved) afterClosePoll.resolve();
      return response.end(saved ? done : waiting);
    }
    return response.writeHead(404).end();
  }, fixtureEmails);
  const actor = await signIn(browser, origin, fixtureEmails[0]);
  const dismiss = actor.locator('#inbox > [data-group="needs you"] .command[data-machine="owner"]')
    .getByRole('button', { name: 'Dismiss', exact: true });
  await dismiss.waitFor();
  const observer = await signIn(browser, origin, fixtureEmails[1]);
  const viewer = observer.context();
  const releaseOld = await oldRead.promise;
  closed = true;
  await observer.close();
  await afterClosePoll.promise;
  const post = actor.waitForResponse(response => response.url() === `${origin}/dismiss` &&
    response.request().method() === 'POST');
  await dismiss.click();
  assert.equal((await post).status(), 200);
  await actor.locator('#inbox > [data-group="done"] .command[data-machine="owner"]').waitFor({ state: 'attached' });
  releaseOld();

  // Fetch the initial page as the viewer without opening a new subscription.
  for (let read = 0; read < 10; read++) {
    const response = await viewer.request.get(origin);
    const html = await response.text();
    assert.equal(/<title>1 need you/.test(html), false, 'the first pre-save answer must not return the dismissed row');
  }
});

test('Fleet Inbox drops a finished answer after its last viewer leaves', async t => {
  const { browser, caller } = await fleetPair(t, '100', '60000');
  const context = await browser.newContext();
  const page = await context.newPage();
  const remoteRow = `.command[data-machine="${machine}"]`;
  await page.goto(caller.origin);
  await page.locator(remoteRow).waitFor({ state: 'attached' });
  await page.close();

  // Fetch the initial HTML without starting another Inbox subscription.
  await waitUntil(async () => {
    const response = await context.request.get(caller.origin);
    assert.ok(response.ok());
    return !(await response.text()).includes(`data-machine="${machine}"`);
  }, 'a polling sweep should drop the inactive viewer’s finished answer');
});

test('Fleet Inbox polls with page subscriptions, retains rows, and fits a phone', async t => {
  const { homes, cli, remote, caller, before, browser } = await fleetPair(t, '100', '600');
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  await context.addInitScript(() => {
    window.notices = [];
    window.Notification = class {
      static permission = 'granted';
      static async requestPermission() { return 'granted'; }
      constructor(title, options) { window.notices.push({ title, options }); }
    };
  });
  const page = await context.newPage();
  await page.goto(caller.origin);
  await page.locator('.command[data-machine="remote-workstation-with-a-long-name"]').first().waitFor();
  if (process.env.FLEET_CAPTURE_BEFORE) {
    for (const [width, height, path] of [[1440, 900, process.env.BEFORE_DESKTOP], [390, 844, process.env.BEFORE_MOBILE]]) {
      await page.setViewportSize({ width, height });
      await page.screenshot({ path, fullPage: true });
      console.log(`Before capture: ${path}`);
    }
    return;
  }
  const remoteRows = page.locator('.command[data-machine="remote-workstation-with-a-long-name"]');
  await remoteRows.first().waitFor();
  await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: caller.origin });
  await remoteRows.getByRole('button', { name: 'Copy', exact: true }).click();
  await remoteRows.locator('[data-copy-status]').filter({ hasText: 'Copied.' }).waitFor();
  const needsYouText = await page.evaluate(() => navigator.clipboard.readText());
  assert.match(needsYouText, /^thirdshift · Needs you\nMachine: remote-workstation-with-a-long-name\n/);
  assert.ok(needsYouText.includes('Remote fixture needs your attention'));
  assert.ok(needsYouText.includes("--machine 'remote-workstation-with-a-long-name'"));
  assert.equal(await page.locator('#peek').isVisible(), false);
  assert.match(await page.title(), /^2 need you/);
  assert.equal(await page.locator('.command').count(), 2);
  await remoteRows.getByRole('button', { name: 'Dismiss', exact: true }).waitFor();
  assert.match(await remoteRows.locator('.machine-tag').textContent(), /remote-workstation/);
  await remoteRows.locator(':scope > .row-head > .ticket-progress').getByText('1 / 2 Tickets complete', { exact: true }).waitFor();
  assert.equal(await page.locator('.command[data-console=""] .ticket-progress').count(), 0, 'local records supply no progress');
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  if (process.env.AFTER_DESKTOP) {
    for (const [width, height, path] of [[1440, 900, process.env.AFTER_DESKTOP], [390, 844, process.env.AFTER_MOBILE]]) {
      await page.setViewportSize({ width, height });
      await page.screenshot({ path, fullPage: true });
    }
  }
  await keepInboxSubscribed(page, caller.origin);
  await page.goto(`${caller.origin}/?machine=remote-workstation-with-a-long-name`);
  await remoteRows.first().waitFor();
  assert.equal(await page.locator('.command').count(), 1);
  await page.getByRole('link', { name: /Ready for review/ }).first().click();
  assert.equal(new URL(page.url()).searchParams.get('machine'), 'remote-workstation-with-a-long-name');
  await page.goto(`${caller.origin}/?machine=${encodeURIComponent(hostname())}`);
  await page.locator('.command').first().waitFor();
  assert.equal(await page.locator('.command').count(), 1, 'local machine filter');
  await page.goto(caller.origin);
  await remoteRows.first().waitFor();
  let releaseRefresh;
  const refreshGate = new Promise(resolve => { releaseRefresh = resolve; });
  let dismissSubmitted = false;
  const holdRefresh = async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === '/dismiss' && request.method() === 'POST') dismissSubmitted = true;
    // Let Fleet refreshes restore Dismiss if a stale answer hides it before the click.
    if (dismissSubmitted && path === '/' && request.method() === 'GET' &&
        !request.isNavigationRequest() && !request.redirectedFrom()) {
      await refreshGate;
    }
    await route.continue();
  };
  await page.route(`${caller.origin}/**`, holdRefresh);
  const undo = page.locator('#dismissal-notices').getByRole('button', { name: 'Undo', exact: true });
  try {
    await remoteRows.getByRole('button', { name: 'Dismiss', exact: true }).click();
    await waitUntil(async () => await remoteRows.locator('button').filter({ hasText: /^Dismiss$/ }).count() === 0, 'remote row leaves Needs you');
    await undo.waitFor();
    assert.equal(await undo.isDisabled(), true, 'Undo waits for the Dismiss refresh before accepting another action');
  } finally {
    releaseRefresh();
    await page.unrouteAll({ behavior: 'wait' });
  }
  // Wait for the owning machine's dismissed row, beyond optimistic removal.
  await remoteRows.locator('form[action="/dismiss/undo"]').waitFor({ state: 'attached' });
  await undo.click();
  await remoteRows.getByRole('button', { name: 'Dismiss', exact: true }).waitFor();
  // Verify Undo survived a reload before starting a fresh notification baseline.
  await page.reload();
  await remoteRows.getByRole('button', { name: 'Dismiss', exact: true }).waitFor();
  await page.getByRole('button', { name: 'Turn notifications on', exact: true }).click();
  await page.getByRole('button', { name: 'Turn notifications off', exact: true }).waitFor();
  // Establish the restored two-row baseline through a real Inbox read.
  await page.waitForFunction(() => JSON.parse(localStorage.getItem('thirdshift:console:notification-count'))?.count === 2);
  assert.equal(await page.evaluate(() => notices.length), 0, 'restoring the baseline does not notify');
  const remotePath = join(homes[1], '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const added = JSON.parse(await readFile(remotePath, 'utf8'));
  added.tickets[1].state = 'merged';
  added.kind = 'Process'; added.process_name = 'custom-build';
  await replaceRecord(remotePath, JSON.stringify(added));
  await remoteRows.locator('.subject[title="Process custom-build on acme/widgets"]').waitFor();
  await remoteRows.locator(':scope > .row-head > .ticket-progress').getByText('2 / 2 Tickets complete', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => notices.length), 0, 'a metadata update keeps the Needs you count unchanged');
  added.name = 'another-remote-command'; added.cause = 'Another remote problem';
  await replaceRecord(remotePath.replace('1-fixture', '2-fixture'), JSON.stringify(added));
  await page.waitForFunction(() => notices.length === 1);
  assert.match(await page.evaluate(() => notices[0].title), /^3 need you/);
  assert.match(await page.evaluate(() => notices[0].options.body), /^remote-workstation/);
  // The owning machine's Ready row keeps its PR facts and qualified links.
  const pr = 'https://github.com/acme/widgets/pull/2174';
  const subjects = { [pr]: { state: 'Open', ci: 'red', mergeable: 'conflicting', title: 'Ready on the Fleet machine' } };
  await replaceRecord(join(homes[1], '.thirdshift/logs/github-inbox.json'), JSON.stringify({ version: 1, subjects }));
  await writeFile(join(homes[1], '.thirdshift/logs/github-inbox.changed'), 'Fleet copy');
  added.name = 'fixture'; added.outcome = 'ready for review'; added.cause = null; added.pull_request = pr;
  await replaceRecord(remotePath, JSON.stringify(added));
  const ready = page.locator('[data-group="ready for review"] > .commands > .command[data-machine="remote-workstation-with-a-long-name"]');
  await ready.getByText('Ready on the Fleet machine', { exact: true }).waitFor({ state: 'attached' });
  for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    for (const section of ['overview', 'ready-for-review']) {
      await page.goto(`${caller.origin}/?section=${section}`);
      const copy = ready.getByRole('button', { name: 'Copy', exact: true });
      await copy.focus();
      await page.keyboard.press('Enter');
      await ready.locator('[data-copy-status]').filter({ hasText: 'Copied.' }).waitFor();
      const text = await page.evaluate(() => navigator.clipboard.readText());
      assert.match(text, /^thirdshift · Ready for review\nMachine: remote-workstation-with-a-long-name\n/);
      for (const fact of [pr, 'Ready on the Fleet machine', 'CI red', 'Merge conflict', 'acme/widgets']) assert.ok(text.includes(fact), fact);
      const selector = await ready.getAttribute('data-command');
      assert.ok(text.includes(`thirdshift show '${selector}' --json --machine 'remote-workstation-with-a-long-name'`));
      for (const attribute of ['data-peek', 'data-log']) {
        const url = new URL(await ready.getAttribute(attribute), caller.origin);
        assert.equal(url.searchParams.get('machine'), 'remote-workstation-with-a-long-name');
        assert.ok(text.includes(url.href));
      }
      assert.ok(text.includes(`${remote.origin}/logs`));
      assert.equal(await page.locator('#peek').isVisible(), false);
      const box = await copy.boundingBox();
      assert.ok(box.x >= 0 && box.x + box.width <= viewport.width);
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      // Opened, the Fleet machines list still fits a long machine name.
      await page.locator('#fleet-machines > summary').click();
      await page.locator('#fleet-machines li').filter({ hasText: 'remote-workstation-with-a-long-name' }).waitFor();
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    }
  }
  await page.goto(`${caller.origin}/?section=overview&machine=${machine}&repository=acme%2Fwidgets`);
  await ready.getByText('Merge conflict', { exact: true }).waitFor();
  const readySection = page.getByRole('group', { name: 'Ready for review', exact: true });
  await readySection.getByRole('combobox', { name: 'Show', exact: true })
    .selectOption({ label: 'Hide CI red or Merge conflict' });
  await Promise.all([
    page.waitForURL(url => url.searchParams.get('ready_filter') === 'hide-problems'),
    readySection.getByRole('button', { name: 'Apply', exact: true }).click(),
  ]);
  assert.equal(new URL(page.url()).searchParams.get('machine'), machine);
  assert.equal(new URL(page.url()).searchParams.get('repository'), 'acme/widgets');
  await readySection.getByText('All pull requests here have CI red or a Merge conflict.').waitFor();
  assert.equal(await ready.count(), 0);
  await page.getByRole('navigation', { name: 'Inbox sections' })
    .getByRole('link', { name: 'Ready for review 0' }).click();
  assert.equal(new URL(page.url()).searchParams.get('ready_filter'), 'hide-problems');
  await readySection.getByText('All pull requests here have CI red or a Merge conflict.').waitFor();
  await page.goto(caller.origin);
  await ready.getByRole('button', { name: 'Copy', exact: true }).waitFor();
  assert.equal(await remoteRows.count(), 2, 'establish both last good rows before revoking access');
  cli(homes[1], ['console', 'token', 'revoke', 'caller']);
  // The folded Fleet machines list still follows each machine's reachability.
  await page.locator('[data-reachability="refused"]').waitFor({ state: 'attached' });
  assert.equal(await remoteRows.count(), 2, 'refused keeps the last good rows');
  await remote.close();
  await page.locator('[data-reachability="unreachable"]').waitFor({ state: 'attached' });
  await remoteRows.first().locator('.machine-tag').waitFor();
  await waitUntil(() => remoteRows.evaluateAll(rows => rows.every(row => row.classList.contains('stale'))), 'last good rows turn grey');
  assert.deepEqual(await files(homes[0]), before, 'remote answers stay in memory');
});

test('Fleet pair machines read their own crontab, so a host steward cannot write to the caller', async t => {
  const host = await mkdtemp(join(tmpdir(), 'thirdshift-fleet-host-crontab-'));
  t.after(() => rm(host, { recursive: true, force: true }));
  const reads = join(host, 'reads');
  const baseline = join(host, 'baseline-taken');
  // A scheduled host steward whose first read waits for the caller's baseline.
  await writeFile(join(host, 'crontab'), `#!/bin/sh
echo "$HOME" >> '${reads}'
for _ in $(seq 200); do [ -e '${baseline}' ] && break; sleep 0.05; done
echo '0 * * * * thirdshift steward'
`, { mode: 0o755 });
  const { homes, remote, caller, before } = await fleetPair(t, '100', '60000', [], `${host}:${process.env.PATH}`);
  await writeFile(baseline, '');
  for (const [{ origin }, row] of [[caller, /Local fixture/], [remote, /Remote fixture/]]) {
    const response = await fetch(origin);
    assert.ok(response.ok, origin);
    assert.match(await response.text(), row);
  }
  assert.equal(await readFile(reads, 'utf8').catch(() => ''), '', 'neither machine reads the host crontab');
  assert.deepEqual(await files(homes[0]), before, 'a first Inbox read records no host schedule');
  await writeFile(join(homes[0], '.thirdshift/logs/remote-row.json'), '{}');
  assert.notDeepEqual(await files(homes[0]), before, 'the comparison still catches a remote row on disk');
});

test('Fleet makes no requests without a page, a slow or old machine cannot block a good one, and the machines list starts folded', async t => {
  const home = await mkdtemp(join(tmpdir(), 'thirdshift-fleet-idle-'));
  const root = join(home, '.thirdshift');
  await mkdir(root);
  await writeFile(join(root, 'config.toml'), '[console]\nport = 0\n');
  const cli = args => execFileSync(consoleBinary(), args, { env: { ...process.env, HOME: home }, encoding: 'utf8' });
  const document = JSON.parse(cli(['status', '--local', '--json']));
  document.active_runs = 3;
  let requests = 0;
  const fixture = createServer((request, response) => {
    if (request.url.endsWith('/api/v1/whoami')) {
      response.end(JSON.stringify({ version: 1, api_version: 'v1', hostname: 'remote-host', thirdshift_version: 'fixture', scopes: ['read'] }));
    } else {
      requests++;
      if (request.url.startsWith('/slow/')) return;
      if (request.url.startsWith('/old/')) { response.writeHead(404); response.end(); return; }
      response.end(JSON.stringify(document));
    }
  });
  await new Promise(resolve => fixture.listen(0, '127.0.0.1', resolve));
  let server, browser;
  t.after(async () => {
    await browser?.close();
    await server?.close();
    fixture.closeAllConnections();
    await new Promise(resolve => fixture.close(resolve));
    await rm(home, { recursive: true, force: true });
  });
  const address = `http://127.0.0.1:${fixture.address().port}`;
  await writeFile(join(root, 'config.toml'), `[console]\nport = 0\nfleet = [${['good', 'slow', 'old'].map(name => `{name = "${name}", address = "${address}/${name}"}`).join(',')}]\n`);
  await writeFile(join(root, 'credentials.toml'), '[fleet]\ngood = "fixture"\nslow = "fixture"\nold = "fixture"\n', { mode: 0o600 });
  server = await testFixtures(t).startConsole({
    env: { ...process.env, HOME: home, THIRDSHIFT_FLEET_INTERVAL_MS: '100' },
  });
  const { origin } = server;
  await new Promise(resolve => setTimeout(resolve, 400));
  assert.equal(requests, 0, 'no page subscription, no Fleet requests');
  browser = await chromium.launch({ headless: true });
  const page = await browser.newPage();
  await page.goto(origin);
  const fold = page.locator('#fleet-machines');
  const summary = fold.locator('summary');
  const machineLines = fold.locator('.fleet-machines li');
  const isOpen = () => fold.evaluate(node => node.open);
  const good = machineLines.filter({ hasText: /^good · ok/ });
  await good.waitFor({ state: 'attached' });
  // Checked first: the slow machine's read fails after three seconds.
  assert.equal(await machineLines.filter({ hasText: /^slow/ }).count(), 0, 'good answer arrives before the slow timeout');
  assert.equal(await isOpen(), false, 'the Fleet machines list starts folded, and a live update keeps it folded');
  assert.equal(await good.isVisible(), false);
  assert.match(await summary.textContent(), /^Fleet machines\s*\d+$/);
  await summary.click();
  await good.waitFor();
  await page.locator('[data-reachability="needs update"]').waitFor();
  assert.match(await page.locator('.active-runs strong').textContent(), /^3 active runs/);
  assert.match(await good.textContent(), /3 active/);
  document.active_runs = 4;
  await good.filter({ hasText: /4 active/ }).waitFor();
  assert.equal(await isOpen(), true, 'a live update keeps the opened list open');
  await summary.focus();
  await page.keyboard.press('Space');
  await good.waitFor({ state: 'hidden' });
  await page.keyboard.press('Enter');
  await good.waitFor();
  await page.reload();
  assert.equal(await isOpen(), false, 'each page load starts folded');
  const phone = await browser.newPage({ javaScriptEnabled: false, viewport: { width: 390, height: 844 } });
  await phone.goto(origin);
  const local = phone.locator('#fleet-machines .fleet-machines li').first();
  assert.equal(await local.isVisible(), false, 'folded without JavaScript');
  await phone.locator('#fleet-machines summary').click();
  await local.waitFor();
  assert.ok(await phone.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await phone.close();
  await page.close();
  await new Promise(resolve => setTimeout(resolve, 400));
  const stopped = requests;
  await new Promise(resolve => setTimeout(resolve, 400));
  assert.equal(requests, stopped, 'closing the last page stops new requests');
});
