const { after } = require("node:test");
const assert = require("node:assert/strict");
const { consoleTests } = require("./console-fixture.cjs");
const { mkdtemp, mkdir, readFile, writeFile, appendFile, utimes, rm } = require("node:fs/promises");
const { tmpdir } = require("node:os");
const { delimiter, join } = require("node:path");
const { chromium } = require("./playwright.cjs");
const { record: traceRecord } = require("./session-trace.cjs");
const { replaceRecord } = require("./records.cjs");

const { test, before, startConsole } = consoleTests();
let home, server, browser, origin;
before(async () => {
  home = await mkdtemp(join(tmpdir(), "thirdshift-console-"));
  const configDir = join(home, ".thirdshift");
  const records = join(configDir, "logs/acme/widgets/commands/issue");
  const bin = join(home, "bin");
  await mkdir(records, { recursive: true });
  // Supply kept GitHub facts and an empty crontab for the reader pages.
  await mkdir(bin);
  await writeFile(join(bin, "gh"), "#!/bin/sh\necho 'GitHub unavailable in the Inbox fixture' >&2\nexit 1\n", { mode: 0o755 });
  await writeFile(join(bin, "crontab"), '#!/bin/sh\n[ "$1" = -l ]\n', { mode: 0o755 });
  await writeFile(join(configDir, "config.toml"), '[console]\nport = 0\nfleet = [{ name = "other.example.test", address = "https://other.example.test" }]\n');
  for (let number = 1; number <= 10; number++) {
    const now = new Date().toISOString();
    await writeFile(join(records, `${number}-fixture.command.json`), JSON.stringify({
      version: 1, kind: "Spec run", repository: "acme/widgets", hostname: "fixture",
      issue: { number, url: `https://github.com/acme/widgets/issues/${number}`, title: "A long title that should wrap on a phone, even with <script>alert('unsafe')</script>" },
      process_id: 0, process_start: "gone", harness: "codex", model: "gpt-6", effort: "high",
      started_at: now, ended_at: now, stages: [], session_log: null,
      outcome: "failed", cause: `distinct fixture failure ${number}`, issue_branch: null, pull_request: null,
      tickets: [{ issue: { number: 98, url: "https://github.com/acme/widgets/issues/98", title: "Build it" }, state: "waiting", blockers: [{ number: 97, url: "https://github.com/acme/widgets/issues/97", title: "First" }] }]
    }));
    await writeFile(join(records, `${number}-fixture.log`), `Full Command output ${number}\n`);
  }
  const security = join(configDir, 'logs/acme/widgets/commands/secure');
  await mkdir(security, { recursive: true });
  const session = join(security, 'secure-fixture-security-audit.logs.jsonl');
  await writeFile(session, traceRecord('Security Session output'));
  await writeFile(join(security, 'secure-fixture.log'), 'Security Command output\n');
  await writeFile(join(security, 'secure-fixture.command.json'), JSON.stringify({
    version: 1, kind: 'Security run', name: 'secure-fixture', repository: 'acme/widgets',
    hostname: 'fixture', process_id: 0, process_start: 'gone', harness: 'codex',
    started_at: '2026-01-01T12:00:00Z', ended_at: '2026-01-01T13:00:00Z',
    stages: [], session_log: session, outcome: 'findings recorded',
    security_findings: [{ title: 'Bound <input> before storage', severity: 'high', url: 'https://github.com/acme/widgets/security/advisories/GHSA-test' }]
  }));
  server = await startConsole({ env: { ...process.env, HOME: home, PATH: [bin, process.env.PATH].join(delimiter),
      THIRDSHIFT_GITHUB_INTERVAL_MS: "3600000" } });
  origin = server.origin;
  browser = await chromium.launch({ headless: true });
});
after(async () => {
  await browser?.close();
  if (home) await rm(home, { recursive: true, force: true });
});

async function pageFor(t, options) {
  const context = await browser.newContext(options);
  t.after(() => context.close());
  const page = await context.newPage();
  return page;
}

async function freezeCopyClock(page) {
  const now = Date.now();
  // Leave time for both browser calls on a busy runner before loading the Inbox.
  await page.clock.install({ time: now - 60_000 });
  await page.clock.pauseAt(now);
}

async function readStartupGitHubAnswer(cache) {
  // The startup read can overwrite a kept-answer fixture installed before it finishes.
  const deadline = Date.now() + 15000;
  for (;;) {
    try {
      return await readFile(cache, 'utf8');
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      assert.ok(Date.now() < deadline, 'Console completed its startup GitHub read');
      await new Promise(resolve => setTimeout(resolve, 25));
    }
  }
}

test('Repository filtering preserves Machine and section through native form navigation', async t => {
  const directory = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const base = JSON.parse(await readFile(join(directory, '1-fixture.command.json'), 'utf8'));
  const paths = [601, 602].map(number => join(directory, `${number}-fixture.command.json`));
  const fixtures = ['acme/widgets', 'acme/gadgets'].map((repository, index) => ({
    ...base, kind: 'Run', name: `repository-filter-${index}`, repository,
    issue: index ? null : { number: 601, url: 'https://github.com/acme/widgets/issues/601', title: 'Filter completed work' },
    outcome: 'merged', cause: null, tickets: [],
  }));
  try {
    await Promise.all(paths.map((path, index) => replaceRecord(path, JSON.stringify(fixtures[index]))));
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      for (const javaScriptEnabled of [true, false]) {
        const page = await pageFor(t, { viewport, javaScriptEnabled });
        await page.goto(`${origin}/?section=done`);
        const form = page.locator('.machine-filter');
        const machine = await form.locator('[name="machine"] option').nth(1).getAttribute('value');
        await form.locator('[name="machine"]').selectOption(machine);
        await form.locator('[name="repository"]').selectOption('acme/widgets');
        if (javaScriptEnabled) {
          const title = `Live filter update at ${viewport.width}px`;
          await replaceRecord(paths[0], JSON.stringify({ ...fixtures[0],
            issue: { ...fixtures[0].issue, title },
          }));
          await page.locator('details[data-group="done"] .issue-title').getByText(title, { exact: true }).waitFor();
          assert.equal(await form.locator('[name="machine"]').inputValue(), machine);
          assert.equal(await form.locator('[name="repository"]').inputValue(), 'acme/widgets');
        }
        await Promise.all([
          page.waitForURL(url => url.searchParams.get('repository') === 'acme/widgets'),
          form.getByRole('button', { name: 'Filter', exact: true }).click(),
        ]);
        assert.equal(new URL(page.url()).searchParams.get('section'), 'done');
        assert.equal(new URL(page.url()).searchParams.get('machine'), machine);
        const rows = page.locator('details[data-group="done"] > .commands > .command');
        assert.equal(await rows.count(), 1);
        assert.match(await rows.textContent(), /acme\/widgets#601/);
        assert.equal(await page.locator('.folders [data-group="done"] .count').textContent(), '1');
        assert.equal(await form.locator('[name="machine"]').inputValue(), machine);
        assert.equal(await form.locator('[name="repository"]').inputValue(), 'acme/widgets');
        assert.deepEqual(await form.locator('[name="repository"] option').allTextContents(),
          ['Every repository', 'acme/gadgets', 'acme/widgets']);
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
        for (const section of ['working', 'done']) {
          await Promise.all([
            page.waitForURL(url => url.searchParams.get('section') === section),
            page.locator(`.folders [data-group="${section}"]`).click(),
          ]);
          assert.equal(new URL(page.url()).searchParams.get('repository'), 'acme/widgets');
          assert.equal(new URL(page.url()).searchParams.get('machine'), machine);
        }
        await form.locator('[name="repository"]').selectOption('');
        await Promise.all([
          page.waitForURL(url => !url.searchParams.get('repository')),
          form.getByRole('button', { name: 'Filter', exact: true }).click(),
        ]);
        assert.equal(await rows.count(), 2);
        assert.equal(new URL(page.url()).searchParams.get('section'), 'done');
        assert.equal(new URL(page.url()).searchParams.get('machine'), machine);
        await page.goto(`${origin}/?section=done&repository=unused%2Frepository`);
        assert.equal(await rows.count(), 0);
        await page.locator('details[data-group="done"]').getByText('Nothing here.', { exact: true }).waitFor();
        await page.close();
      }
    }
  } finally {
    await Promise.all(paths.map(path => rm(path, { force: true })));
  }
});

test('Submitting Repository after navigating from Overview keeps the displayed folder', async t => {
  const page = await pageFor(t);
  // No live refresh can accidentally repair the form before submission.
  await page.route('**/events', route => route.abort());
  await page.goto(`${origin}/?section=overview`);
  await page.locator('.folders [data-group="done"]').click();
  await page.waitForURL(url => url.searchParams.get('section') === 'done');
  const form = page.locator('.machine-filter');
  await form.locator('[name="repository"]').selectOption('acme/widgets');
  await Promise.all([
    page.waitForURL(url => url.searchParams.get('repository') === 'acme/widgets'),
    form.getByRole('button', { name: 'Filter', exact: true }).click(),
  ]);
  assert.equal(new URL(page.url()).searchParams.get('section'), 'done',
    'submitting Repository must preserve the displayed Done section');
});

test('Done headers keep Command kinds and outcomes readable on desktop and phones', async t => {
  const directory = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const paths = [1, 2, 3, 4, 5].map(number => join(directory, `${number}-fixture.command.json`));
  const originals = await Promise.all(paths.map(path => readFile(path, 'utf8')));
  const base = JSON.parse(originals[0]);
  const process = 'nightly-maintenance-of-every-service-in-the-development-environment';
  const cases = [
    ['Run', null, 'Ticket run'],
    ['Spec run', null, 'Spec run'],
    ['Triage run', null, 'Triage run'],
    ['Review run', null, 'Review run'],
    ['Process', process, `Process ${process}`],
  ];
  const fixtures = cases.map(([kind, process_name], index) => ({ ...base, kind, process_name,
    name: `done-kind-${index}`, tickets: index === 1 ? base.tickets : [], cause: null, outcome: 'merged',
    issue: { number: 42, url: 'https://github.com/acme/widgets/issues/42', title: 'Identify completed work' },
  }));
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      for (const javaScriptEnabled of [true, false]) {
        await Promise.all(paths.map((path, index) => replaceRecord(path, JSON.stringify(fixtures[index]))));
        const page = await pageFor(t, { viewport, javaScriptEnabled });
        await page.goto(`${origin}/?section=done`);
        const heads = paths.map((_, index) => page.locator(`#inbox .command[data-command*="${index + 1}-fixture.command.json"] > .row-head`));
        for (const family of ['focus', 'plain', 'press', 'signal', 'garden', 'factory']) {
          for (const mode of ['light', 'dark']) {
            const theme = `${family}-${mode}`;
            await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
            await page.evaluate(() => document.fonts.ready);
            for (const [index, [, , label]] of cases.entries()) {
              assert.equal(await heads[index].locator('.command-kind').textContent(), label);
              assert.equal(await heads[index].locator('.subject a').getAttribute('href'), fixtures[index].issue.url);
              const fields = ['.command-kind', '.state', '.subject-issue', '.issue-title', '.gist', '.age'];
              if (index === 1) fields.push('.ticket-progress');
              for (const field of fields) {
                const layout = await heads[index].locator(field).evaluate(node => {
                  const box = node.getBoundingClientRect();
                  const range = document.createRange();
                  range.selectNodeContents(node);
                  const rects = [...range.getClientRects()];
                  return { box: box.toJSON(), rects: rects.map(rect => rect.toJSON()), visible: box.width > 0 && box.height > 0 && rects.length > 0 && rects.every(rect =>
                    rect.left >= box.left - 1 && rect.right <= box.right + 1 &&
                    rect.left >= 0 && rect.right <= innerWidth) };
                });
                assert.ok(layout.visible, `${field} must be readable for ${label}, ${theme}, ${viewport.width}px, JS=${javaScriptEnabled}: ${JSON.stringify(layout)}`);
              }
              assert.equal(await heads[index].locator('.gist').textContent(), 'merged');
            }
            assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
          }
        }
        assert.equal(await page.locator('body').evaluate(node => node.classList.contains('peek-open')), false);
        if (javaScriptEnabled) {
          await replaceRecord(paths[0], JSON.stringify({ ...fixtures[0], kind: 'Fix run' }));
          await heads[0].locator('.command-kind').getByText('Fix run', { exact: true }).waitFor();
        }
        await page.reload();
        assert.equal(await heads[0].locator('.command-kind').textContent(), javaScriptEnabled ? 'Fix run' : 'Ticket run');
        await page.close();
      }
    }
  } finally {
    await Promise.all(paths.map((path, index) => replaceRecord(path, originals[index])));
  }
});

async function assertGitHubOpensNewTab(page, link, url, useKeyboard = false) {
  const inboxUrl = page.url();
  await page.context().route(url, route => route.fulfill({ body: 'GitHub target' }), { times: 1 });
  const [tab] = await Promise.all([
    page.waitForEvent('popup'),
    useKeyboard ? link.press('Enter') : link.click(),
  ]);
  try {
    await tab.waitForURL(url);
    await tab.getByText('GitHub target', { exact: true }).waitFor();
    assert.equal(await tab.evaluate(() => window.opener === null), true);
    assert.equal(page.url(), inboxUrl);
    assert.equal(await link.isVisible(), true);
  } finally {
    await tab.close();
  }
}

test('Needs you Review and Triage headers prefer PR links and keep issue and Command fallbacks', async t => {
  const directory = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const paths = [1, 2, 3, 4, 5].map(number => join(directory, `${number}-fixture.command.json`));
  const originals = await Promise.all(paths.map(path => readFile(path, 'utf8')));
  const base = JSON.parse(originals[0]);
  const cases = [
    ['Review run', null, 301, '/pull/301'],
    ['Review run', 302, 402, '/pull/402'],
    ['Triage run', 303, null, '/issues/303'],
    ['Triage run', 304, 404, '/pull/404'],
    ['Triage run', null, null, null],
  ];
  try {
    for (const [index, [kind, issue, pr]] of cases.entries()) {
      await replaceRecord(paths[index], JSON.stringify({ ...base, kind,
        name: `target-fixture-${index}`, tickets: [], cause: `Target failure ${index}`,
        issue: issue ? { number: issue, url: `https://github.com/acme/widgets/issues/${issue}`, title: 'Investigate cache misses' } : null,
        pull_request: pr ? `https://github.com/acme/widgets/pull/${pr}` : null,
      }));
    }
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const page = await pageFor(t, { viewport });
      for (const section of ['overview', 'needs-you']) {
        for (const [index, [, issue, pr, suffix]] of cases.entries()) {
          await page.goto(`${origin}/?section=${section}`);
          const head = page.locator(`#inbox .command[data-command*="${index + 1}-fixture.command.json"] > .row-head`);
          if (!suffix) {
            await head.getByText('target-fixture-4', { exact: true }).waitFor();
            assert.equal(await head.getByRole('link').count(), 0);
            continue;
          }
          const url = `https://github.com/acme/widgets${suffix}`;
          const link = head.locator(`.subject > a[href="${url}"]`);
          await link.waitFor({ state: 'visible' });
          assert.equal(await link.textContent(), `acme/widgets#${pr ?? issue}`);
          if (pr && issue) assert.equal(await head.locator(`a[href$="/issues/${issue}"]`).count(), 0);
          await assertGitHubOpensNewTab(page, link, url);
        }
      }
    }
  } finally {
    await Promise.all(paths.map((path, index) => replaceRecord(path, originals[index])));
  }
});

test('Ready for review GitHub links open in new tabs for single and grouped pull requests', async t => {
  const directory = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const fixture = JSON.parse(await readFile(join(directory, '1-fixture.command.json'), 'utf8'));
  const paths = ['single-review', 'grouped-review-first', 'grouped-review-second']
    .map(name => join(directory, `${name}.command.json`));
  const singlePr = 'https://github.com/acme/widgets/pull/701';
  const groupedPr = 'https://github.com/acme/widgets/pull/702';
  const page = await pageFor(t);
  try {
    for (const [index, pullRequest] of [singlePr, groupedPr, groupedPr].entries()) {
      await replaceRecord(paths[index], JSON.stringify({ ...fixture, kind: 'Run', issue: null,
        outcome: 'ready for review', cause: null, tickets: [], pull_request: pullRequest,
      }));
    }
    const inboxSections = page.getByRole('navigation', { name: 'Inbox sections' });
    const ready = page.getByRole('group', { name: 'Ready for review', exact: true });
    const singleLink = ready.locator(`:scope > .commands > .command .row-head .subject a[href="${singlePr}"]`);
    const groupedLink = ready.getByRole('heading', { name: 'acme/widgets#702', exact: true }).getByRole('link');
    await page.goto(origin);
    await assertGitHubOpensNewTab(page, singleLink, singlePr);
    await assertGitHubOpensNewTab(page, groupedLink, groupedPr);

    await Promise.all([
      page.waitForURL(url => url.searchParams.get('section') === 'ready-for-review'),
      inboxSections.getByRole('link', { name: /Ready for review/ }).click(),
    ]);
    await assertGitHubOpensNewTab(page, singleLink, singlePr);
    await assertGitHubOpensNewTab(page, groupedLink, groupedPr);

    const fallback = await pageFor(t, { javaScriptEnabled: false });
    await fallback.goto(`${origin}/?section=ready-for-review`);
    const bodyPr = fallback.locator(`#inbox .pr a[href="${singlePr}"]`);
    await assertGitHubOpensNewTab(fallback, bodyPr, singlePr);
  } finally {
    await Promise.all(paths.map(path => rm(path, { force: true })));
  }
});

test('Ticket progress stays visible with stage and health, updates, and follows a dispatched Spec', { skip: process.platform !== 'linux' }, async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const fixture = JSON.parse(original);
  const stat = await readFile(`/proc/${server.pid}/stat`, 'utf8');
  const start = `${(await readFile('/proc/sys/kernel/random/boot_id', 'utf8')).trim()}:${stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]}`;
  const began = new Date(Date.now() - 15 * 60 * 1000).toISOString();
  const log = path.replace('.command.json', '.log');
  Object.assign(fixture, {
    name: 'spec-progress', process_id: server.pid, process_start: start,
    started_at: began, ended_at: null, outcome: null, cause: null,
    stages: [{ name: 'Tickets', began_at: began, session_log: null }],
    tickets: ['merged', 'merged', 'running', 'failed', 'waiting', 'not started'].map((state, index) => ({
      issue: { number: 310 + index, url: `https://github.com/acme/widgets/issues/${310 + index}`, title: `Ticket ${index}` },
      state, blockers: [],
    })),
  });
  const page = await pageFor(t);
  const row = page.locator('#inbox > .group > .commands > .command[data-command*="1-fixture.command.json"]');
  const head = row.locator(':scope > .row-head');
  const progress = head.locator('.ticket-progress');
  try {
    await utimes(log, new Date(began), new Date(began));
    await replaceRecord(path, JSON.stringify(fixture));
    await page.goto(`${origin}/?section=overview`);
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(viewport);
      for (const family of ['focus', 'plain', 'press', 'signal', 'garden', 'factory']) {
        await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, `${family}-light`);
        await progress.getByText('2 / 6 Tickets complete', { exact: true }).waitFor();
        await head.locator('.gist').getByText(/Tickets.*silent 15 min/).waitFor();
        assert.equal(await head.locator('.state').textContent(), 'Silent');
        assert.equal(await progress.evaluate(el => el.scrollWidth <= el.clientWidth), true, `${family}: full counter`);
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${family}: page fits`);
      }
    }
    fixture.tickets[2].state = 'merged';
    await replaceRecord(path, JSON.stringify(fixture));
    await progress.getByText('3 / 6 Tickets complete', { exact: true }).waitFor();

    const now = new Date().toISOString();
    const spec = { ...fixture, started_at: now, tickets: fixture.tickets.map(ticket => ({ ...ticket, state: 'merged' })),
      stages: [{ name: 'Spec review', began_at: now, session_log: null }] };
    Object.assign(fixture, { kind: 'Pickup run', name: 'pickup-progress', issue: null, tickets: [],
      stages: [{ name: 'dispatched Spec run', began_at: now, session_log: null }], dispatched: [spec] });
    await replaceRecord(path, JSON.stringify(fixture));
    await progress.getByText('6 / 6 Tickets complete', { exact: true }).waitFor();
    assert.equal(await row.getAttribute('data-live'), 'true', 'Tickets complete still leaves Spec review running');
    assert.equal(await row.evaluate(el => el.closest('.group').dataset.group), 'working');
    assert.equal(await row.locator(':scope > .children').isVisible(), false, 'progress is on the visible Pass row');
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(viewport);
      await progress.waitFor({ state: 'visible' });
      await head.locator('.gist').waitFor({ state: 'visible' });
      assert.equal(await progress.evaluate(el => el.scrollWidth <= el.clientWidth), true);
    }
    fixture.outcome = 'failed'; fixture.ended_at = now;
    fixture.dispatched[0].outcome = 'failed'; fixture.dispatched[0].ended_at = now;
    await replaceRecord(path, JSON.stringify(fixture));
    await head.locator('.state').getByText('Failed', { exact: true }).waitFor();
    assert.equal(await progress.textContent(), '6 / 6 Tickets complete', 'ended accounting is retained');
  } finally {
    await replaceRecord(path, original);
    await utimes(log, new Date(), new Date());
  }
});

test('the header machine name returns to the full Overview from filtered and secondary pages', async t => {
  for (const javaScriptEnabled of [true, false]) {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      await t.test(`${viewport.width}px, JavaScript ${javaScriptEnabled}`, async t => {
        const page = await pageFor(t, { javaScriptEnabled, viewport });
        await page.goto(origin);
        const hostname = await page.locator('header h1').textContent();
        for (const path of [
          `/?machine=${encodeURIComponent(hostname)}`,
          '/?section=done',
          `/?section=done&machine=${encodeURIComponent(hostname)}`,
          `/cronjobs?machine=${encodeURIComponent(hostname)}`,
          '/logs',
          '/?page=stages',
        ]) {
          await page.goto(`${origin}${path}`);
          const link = page.locator('header h1').getByRole('link', { name: hostname, exact: true });
          assert.equal(await link.getAttribute('href'), '/?section=overview', path);
          await link.click();
          await page.waitForURL(`${origin}/?section=overview`);
          assert.equal(await page.locator('select[name="machine"]').inputValue(), '', path);
          await page.locator('#inbox [data-group="needs you"] .command').first().waitFor();
        }
        await page.goto(`${origin}/?section=done`);
        await page.keyboard.press('Tab');
        assert.equal(await page.locator('header h1 a').evaluate(el => el === document.activeElement), true);
        await page.keyboard.press('Enter');
        await page.waitForURL(`${origin}/?section=overview`);
      });
    }
  }
});

test('the header link keeps each Theme heading colour and underlines on hover and keyboard focus', async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  const link = page.locator('header h1 a');
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    for (const family of ['focus', 'plain', 'press', 'signal', 'garden', 'factory']) {
      for (const mode of ['auto', 'light', 'dark']) {
        const theme = `${family}-${mode}`;
        await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
        const style = await link.evaluate(el => ({
          colour: getComputedStyle(el).color,
          heading: getComputedStyle(el.parentElement).color,
          decoration: getComputedStyle(el).textDecorationLine,
        }));
        assert.equal(style.colour, style.heading, `${theme} on ${colorScheme}`);
        assert.equal(style.decoration, 'none', `${theme} at rest`);
      }
    }
  }
  await link.hover();
  assert.equal(await link.evaluate(el => getComputedStyle(el).textDecorationLine), 'underline');
  await page.mouse.move(0, 0);
  await page.keyboard.press('Tab');
  assert.equal(await link.evaluate(el => el.matches(':focus-visible')), true);
  assert.equal(await link.evaluate(el => getComputedStyle(el).textDecorationLine), 'underline');
});

test('Paused rows and Command details copy the saved resume command', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const fixture = JSON.parse(original);
  const resume = "thirdshift experiment 'feature with spaces' --yes";
  fixture.outcome = 'paused';
  fixture.kind = 'Experiment';
  fixture.resume_command = resume;
  fixture.cause = 'Command paused at a plan-limit warning: Claude seven-day window at 86%, resets Fri Oct 30 22:00 UTC';
  fixture.limit = { harness: 'claude', window: 'seven_day', utilization: 0.86, resets_at: '2026-10-30T22:00:00Z' };
  const page = await pageFor(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  await freezeCopyClock(page);
  try {
    await replaceRecord(path, JSON.stringify(fixture));
    await page.goto(`${origin}/?section=needs-you`);
    const row = page.locator('#inbox li.command[data-state="Paused"]');
    await row.getByText(/resets Fri Oct 30 22:00/).waitFor();
    const copy = row.getByRole('button', { name: 'Copy resume command', exact: true });
    const status = row.locator('.peek-cli [role="status"]');
    await copy.click();
    await status.filter({ hasText: /^CLI copied\.$/ }).waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), resume);
    await page.clock.fastForward(1500);
    fixture.cause += ' Updated after copying.';
    await replaceRecord(path, JSON.stringify(fixture));
    await row.getByText(fixture.cause, { exact: true }).waitFor();
    assert.equal(await status.textContent(), 'CLI copied.');
    await page.clock.fastForward(2000);
    assert.equal(await status.textContent(), '');

    await copy.click();
    await status.filter({ hasText: /^CLI copied\.$/ }).waitFor();
    await page.evaluate(() => {
      navigator.clipboard.writeText = () => Promise.reject(new DOMException('refused', 'NotAllowedError'));
    });
    await copy.click();
    await status.filter({ hasText: 'Selected; copy it with your keyboard.' }).waitFor();
    await page.clock.fastForward(3500);
    assert.equal(await status.textContent(), 'Selected; copy it with your keyboard.');
    assert.equal(await page.evaluate(() => getSelection().toString()), resume);
    await page.evaluate(() => { delete navigator.clipboard.writeText; });

    await row.locator('.state').click();
    const details = page.locator('#peek-content');
    await details.getByRole('button', { name: 'Copy resume command', exact: true }).click();
    await details.getByText('CLI copied.', { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), resume);
    assert.equal(await details.getByText(/^Failed:/).count(), 0);
  } finally {
    await replaceRecord(path, original);
  }
});

test('A Sign-off hold names its check and label in Ready for review', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const cause = 'Sign-off hold for "Visual sign-off" (label "needs-sign-off")';
  const pullRequest = 'https://github.com/acme/widgets/pull/224';
  try {
    await replaceRecord(path, JSON.stringify({
      ...JSON.parse(original), outcome: 'ready for review', pull_request: pullRequest, cause, tickets: [],
    }));
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const page = await pageFor(t, { viewport });
      await page.goto(origin);
      await folder(page, 'ready for review').click();
      const row = page.locator('#inbox [data-group="ready for review"] li.command[data-state="Ready"]')
        .filter({ has: page.locator('a[href="' + pullRequest + '"]') });
      await row.getByText(cause, { exact: true }).waitFor();
    }
  } finally {
    await replaceRecord(path, original);
  }
});

test('Copy fix command works on ready Inbox rows and in Command details', async t => {
  const logs = join(home, '.thirdshift/logs');
  const path = join(logs, 'acme/widgets/commands/issue/1-fixture.command.json');
  const groupedPath = join(logs, 'acme/widgets/commands/issue/42-grouped-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const cache = join(logs, 'github-inbox.json');
  const previous = await readFile(cache, 'utf8').catch(error => {
    if (error.code !== 'ENOENT') throw error;
    return null;
  });
  const fixture = { ...JSON.parse(original), kind: 'Review run', issue: null, tickets: [], cause: null,
    pull_request: 'https://github.com/acme/widgets/pull/42' };
  const cli = `thirdshift fix ${fixture.pull_request}`;
  async function assertCopiesCommand(page, surface, copy) {
    await page.evaluate(() => navigator.clipboard.writeText(''));
    await copy.click();
    await surface.getByText('CLI copied.', { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), cli);
  }

  async function copyFromRow(page, row) {
    const copy = row.getByRole('button', { name: 'Copy fix command', exact: true });
    await copy.waitFor();
    assert.equal(await row.getByText(cli, { exact: true }).isVisible(), false, 'Fix command is absent from the row');
    await assertCopiesCommand(page, row, copy);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Row fits the viewport');
  }

  async function selectFromRow(page, row) {
    await page.evaluate(() => {
      navigator.clipboard.writeText = () => Promise.reject(new DOMException('refused', 'NotAllowedError'));
    });
    await row.getByRole('button', { name: 'Copy fix command', exact: true }).press('Enter');
    const dialog = page.getByRole('dialog', { name: 'Copy command', exact: true });
    const field = dialog.getByRole('textbox', { name: 'Command to copy', exact: true });
    await field.waitFor();
    assert.equal(await field.evaluate(input => input.value.slice(input.selectionStart, input.selectionEnd)), cli);
    await dialog.getByRole('status').filter({ hasText: 'Selected; copy it with your keyboard.' }).waitFor();
    await page.keyboard.press('Escape');
    await dialog.waitFor({ state: 'hidden' });
    await page.evaluate(() => { delete navigator.clipboard.writeText; });
  }
  try {
    for (const width of [1440, 390]) {
      const page = await pageFor(t, { viewport: { width, height: width === 390 ? 844 : 900 } });
      await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
      for (const [outcome, ci, mergeable, offered] of [
        ['ready for review', 'red', 'mergeable', true],
        ['ready for review', 'green', 'conflicting', true],
        ['ready for review', 'red', 'conflicting', true],
        ['ready for review', 'pending', 'conflicting', true],
        ['ready for review', 'green', 'mergeable', false],
        ['ready for review', 'unknown', 'unknown', false],
        ['failed', 'red', 'conflicting', false],
      ]) {
        await replaceRecord(path, JSON.stringify({ ...fixture, outcome }));
        await replaceRecord(cache, JSON.stringify({ version: 1, subjects: {
          [fixture.pull_request]: { state: 'Open', ci, mergeable, title: 'Repair these widgets' },
        } }));
        await writeFile(join(logs, 'github-inbox.changed'), `${width}:${outcome}:${ci}:${mergeable}`);
        await page.goto(`${origin}/?section=${outcome === 'failed' ? 'needs-you' : 'ready-for-review'}`);
        const row = page.locator('.command[data-command$="1-fixture.command.json"]');
        await row.waitFor();
        const copy = row.getByRole('button', { name: 'Copy fix command', exact: true });
        assert.equal(await copy.count(), offered ? 1 : 0, `${width}:${outcome}:${ci}:${mergeable}`);
        // This Console knows no Launch directory: retain the copy fallback alone.
        assert.equal(await row.getByRole('button', { name: 'Start Fix run', exact: true }).count(), 0);
        if (offered) {
          await copyFromRow(page, row);
          if (ci === 'red' && mergeable === 'mergeable') await selectFromRow(page, row);
        }
        await row.locator('.state').click();
        const details = page.locator('#peek-content');
        await details.locator('h2').waitFor();
        const detailCopy = details.getByRole('button', { name: 'Copy fix command', exact: true });
        assert.equal(await detailCopy.count(), offered ? 1 : 0, `${width}:${outcome}:${ci}:${mergeable} Peek`);
        if (offered) {
          await details.getByText(cli, { exact: true }).waitFor();
          await assertCopiesCommand(page, details, detailCopy);
        }
      }

      await replaceRecord(path, JSON.stringify({ ...fixture, outcome: 'ready for review' }));
      await replaceRecord(groupedPath, JSON.stringify({ ...fixture, kind: 'Fix run', outcome: 'ready for review' }));
      await page.goto(`${origin}/?section=ready-for-review`);
      const group = page.locator('.review-group').filter({ has: page.getByRole('link', { name: 'acme/widgets#42', exact: true }) });
      await group.getByText('2 contributing Commands', { exact: true }).click();
      const members = group.getByRole('list', { name: 'Contributing Commands', exact: true });
      const member = members.locator('[data-command$="1-fixture.command.json"]');
      await copyFromRow(page, member);
      await copyFromRow(page, members.locator('[data-command$="42-grouped-fixture.command.json"]'));
      await selectFromRow(page, member);
      await rm(groupedPath);
    }
  } finally {
    await rm(groupedPath, { force: true });
    await replaceRecord(path, original);
    if (previous === null) await rm(cache, { force: true });
    else await replaceRecord(cache, previous);
    await writeFile(join(logs, 'github-inbox.changed'), 'restored');
  }
});

test('A later Command takes up ready and failed Inbox rows on its pull request', async t => {
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const base = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
  const paths = [351, 352, 353].map(number => join(dir, `${number}-fixture.command.json`));
  const old = new Date(Date.now() - 3 * 86400000).toISOString();
  const fixture = { ...base, issue: null, tickets: [], kind: 'Review run',
    pull_request: 'https://github.com/acme/widgets/pull/351', started_at: old, ended_at: old };
  const page = await pageFor(t);
  const rowFor = index => page.locator(`.command[data-command$="${[351, 352, 353][index]}-fixture.command.json"]`);
  try {
    await replaceRecord(paths[0], JSON.stringify({ ...fixture, outcome: 'ready for review', cause: null }));
    await replaceRecord(paths[1], JSON.stringify({ ...fixture, outcome: 'failed', cause: 'Waiting for a Fix run' }));
    await page.goto(origin);
    await page.locator('#inbox > [data-group="ready for review"]').locator(rowFor(0)).waitFor();
    await page.locator('#inbox > [data-group="needs you"]').locator(rowFor(1)).waitFor();
    const now = new Date().toISOString();
    await replaceRecord(paths[2], JSON.stringify({ ...fixture, kind: 'Fix run', started_at: now, ended_at: now, outcome: 'ready for review', cause: null }));
    await page.goto(`${origin}/?section=resolved`);
    for (const [index, from] of [[0, 'ready for review'], [1, 'needs you']]) {
      const row = page.locator('#inbox > [data-group="resolved"]').locator(rowFor(index));
      await row.waitFor();
      assert.match(await row.locator('.left').textContent(), new RegExp(`left ${from}: taken up by a later Command started at`));
    }
  } finally {
    await Promise.all(paths.map(path => rm(path, { force: true })));
  }
});

test('Inbox keeps issue numbers visible for long repository and Process subjects', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const fixture = JSON.parse(original);
  fixture.repository = 'Educational-Travel-Adventures/some-long-repository-name';
  fixture.issue = { number: 123, url: `https://github.com/${fixture.repository}/issues/123`, title: 'Keep the issue number visible' };
  const page = await pageFor(t, { viewport: { width: 1440, height: 900 } });
  try {
    for (const process of [null, 'nightly']) {
      await t.test(process ? 'Process issue' : 'ordinary issue', async () => {
        fixture.kind = process ? 'Process' : 'Spec run';
        fixture.process_name = process;
        await replaceRecord(path, JSON.stringify(fixture));
        await page.goto(`${origin}/?section=needs-you`);
        await page.evaluate(() => document.fonts.ready);
        const subject = page.locator('#inbox .row-head > .subject').filter({ has: page.locator(`a[href="${fixture.issue.url}"]`) });
        const visibility = await subject.evaluate(node => {
          const texts = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
          let text;
          while ((text = texts.nextNode()) && !text.textContent.endsWith('#123')) {}
          const range = document.createRange();
          range.setStart(text, text.length - 4);
          range.setEnd(text, text.length);
          const number = range.getBoundingClientRect();
          const subject = node.getBoundingClientRect();
          return { left: number.left, right: number.right, subjectLeft: subject.left, subjectRight: subject.right };
        });
        assert.ok(visibility.left >= visibility.subjectLeft && visibility.right <= visibility.subjectRight + 1,
          `#123 must be visible inside its subject: ${JSON.stringify(visibility)}`);
        const full = `${process ? 'Process nightly · ' : ''}${fixture.repository}#123`;
        assert.equal(await subject.textContent(), full);
        assert.equal(await subject.getAttribute('title'), full);
        assert.equal(await subject.locator('a').getAttribute('href'), fixture.issue.url);
        // Insert and measure in one browser task so a live refresh cannot
        // remove the fixture tag before its layout is checked.
        const tagged = await subject.evaluate(node => {
          const tag = document.createElement('span');
          tag.className = 'account-tag';
          tag.textContent = 'conductor';
          node.prepend(tag, ' ');
          const subject = node.getBoundingClientRect();
          const account = node.querySelector('.account-tag').getBoundingClientRect();
          const issue = node.querySelector('.subject-issue').getBoundingClientRect();
          return { left: account.left, right: issue.right, subjectLeft: subject.left, subjectRight: subject.right,
            accountTop: account.top, accountBottom: account.bottom, issueTop: issue.top, issueBottom: issue.bottom };
        });
        assert.ok(tagged.left >= tagged.subjectLeft && tagged.right <= tagged.subjectRight + 1,
          `account and #123 must fit inside the subject: ${JSON.stringify(tagged)}`);
        assert.ok(tagged.accountTop < tagged.issueBottom && tagged.issueTop < tagged.accountBottom,
          `account and #123 must share one line: ${JSON.stringify(tagged)}`);
      });
    }
    fixture.issue = null;
    fixture.name = 'fixture';
    for (const process of [null, 'nightly']) {
      await t.test(process ? 'Process without an issue' : 'Command without an issue', async () => {
        fixture.kind = process ? 'Process' : 'Spec run';
        fixture.process_name = process;
        await replaceRecord(path, JSON.stringify(fixture));
        await page.goto(`${origin}/?section=needs-you`);
        const full = `${process ? 'Process nightly' : 'fixture'} on ${fixture.repository}`;
        const subject = page.locator(`#inbox .row-head > .subject[title="${full}"]`);
        assert.equal(await subject.getAttribute('title'), full);
        assert.equal(await subject.locator('a').count(), 0);
        assert.equal(await subject.textContent(), `${fixture.repository} ${process ? 'Process nightly' : 'fixture'}`);
      });
    }
  } finally {
    await replaceRecord(path, original);
  }
});

test('Inbox shows the repository of Commands without an issue before opening Details', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const fixture = JSON.parse(original);
  fixture.issue = null;
  fixture.tickets = [];
  const page = await pageFor(t);
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(viewport);
      for (const [kind, name, process] of [
        ['Security run', 'secure-20261106T070021-0500', null],
        ['Triage run', 'triage-20261106T070021-0500', null],
        ['Process', 'process-20261106T070021-0500', 'nightly-maintenance'],
      ]) {
        for (const repository of ['JacobStephens2/quadrille', 'Educational-Travel-Adventures/some-long-repository-name']) {
          await t.test(`${kind} on ${repository} at ${viewport.width}px`, async () => {
            Object.assign(fixture, { kind, name, process_name: process, repository });
            await replaceRecord(path, JSON.stringify(fixture));
            await page.goto(`${origin}/?section=needs-you`);
            await page.evaluate(() => document.fonts.ready);
            const subject = page.locator('#inbox .command[data-command*="1-fixture.command.json"] > .row-head > .subject');
            const visibility = await subject.evaluate((node, repository) => {
              const texts = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
              let text;
              while ((text = texts.nextNode()) && !text.textContent.includes(repository)) {}
              if (!text) return { visible: false, reason: 'repository missing' };
              const range = document.createRange();
              const start = text.textContent.indexOf(repository);
              range.setStart(text, start);
              range.setEnd(text, start + repository.length);
              const subject = node.getBoundingClientRect();
              const rects = [...range.getClientRects()];
              return { visible: rects.length > 0 && rects.every(rect =>
                rect.left >= subject.left - 1 && rect.right <= subject.right + 1 &&
                rect.top >= subject.top - 1 && rect.bottom <= subject.bottom + 1 &&
                rect.left >= 0 && rect.right <= innerWidth),
              subject: subject.toJSON(), repository: rects.map(rect => rect.toJSON()) };
            }, repository);
            assert.ok(visibility.visible, `repository must be readable in the row: ${JSON.stringify(visibility)}`);
            assert.equal(await subject.getAttribute('title'), `${process ? `Process ${process}` : name} on ${repository}`);
            assert.equal(await page.locator('body').evaluate(node => node.scrollWidth > innerWidth), false);
            assert.equal(await page.locator('body').evaluate(node => node.classList.contains('peek-open')), false);
          });
        }
      }
    }
  } finally {
    await replaceRecord(path, original);
  }
});

test('Inbox shows a full Command name without JavaScript on a phone', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const fixture = JSON.parse(original);
  const process = 'nightly-maintenance-of-every-service-in-the-development-environment';
  Object.assign(fixture, { kind: 'Process', process_name: process, issue: null, tickets: [] });
  const page = await pageFor(t, { javaScriptEnabled: false, viewport: { width: 390, height: 844 } });
  try {
    await replaceRecord(path, JSON.stringify(fixture));
    await page.goto(`${origin}/?section=needs-you`);
    const command = page.locator('#inbox .subject-command', { hasText: process });
    assert.equal(await command.textContent(), `Process ${process}`);
    const dimensions = await command.evaluate(node => ({ width: node.clientWidth, fullWidth: node.scrollWidth }));
    assert.ok(dimensions.fullWidth <= dimensions.width,
      `Without JavaScript the full Command name must be readable: ${JSON.stringify(dimensions)}`);
  } finally {
    await replaceRecord(path, original);
  }
});

test('Command details times out a held request and can be opened again', async t => {
  const page = await pageFor(t);
  await page.clock.install();
  let release;
  const held = new Promise(resolve => { release = resolve; });
  await page.route('**/peek?*', async route => {
    await held;
    await route.continue();
  });
  try {
    await page.goto(`${origin}/?page=security`);
    const requested = page.waitForRequest('**/peek?*');
    await page.locator('.command .state').first().click();
    await requested;
    await page.clock.fastForward(15000);
    await page.getByText('Details unavailable. Reload to try again.', { exact: true })
      .waitFor({ timeout: 2000 });
  } finally {
    release();
    await page.unrouteAll({ behavior: 'wait' });
  }
  await page.locator('[data-close-peek]').click();
  await page.locator('.command .state').first().click();
  await page.locator('#peek dt').first().waitFor();
});

// Overview combines the current groups; folders can filter to one section.
const folder = (page, group) => page.locator(`#inbox .folders a[data-group="${group}"]`);
const shownGroup = page => page.locator('#inbox > .group:not([hidden])');
const shownGroups = page => shownGroup(page).evaluateAll(groups => groups.map(group => group.dataset.group));
const overviewGroups = ['needs you', 'ready for review', 'landing', 'working', 'done', 'resolved'];

test('Copied status command is unavailable for a link-only Machine', async t => {
  const page = await pageFor(t);
  await page.goto(`${origin}/?section=working&machine=other.example.test`);
  const button = page.getByRole('button', { name: 'Copy CLI command for Working' });
  await button.waitFor();
  assert.equal(await button.isDisabled(), true);
  assert.equal(await button.getAttribute('data-copy-group-command'), null);
});

test('Copy CLI command follows the displayed Inbox group and Machine', async t => {
  for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
    const page = await pageFor(t, { viewport });
    await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
    await page.goto(origin);
    const folders = page.getByRole('navigation', { name: 'Inbox sections' });
    const machine = page.locator('.machine-filter select[name="machine"]');
    const local = await machine.locator('option').nth(1).getAttribute('value');
    await machine.selectOption(local);

    for (const group of overviewGroups) {
      const section = page.locator(`#inbox > [data-group="${group}"]`);
      const button = section.getByRole('button', { name: /^Copy CLI command/ });
      const slug = group.replaceAll(' ', '-');
      const groupCommand = `thirdshift status --group ${slug}`;
      const open = await section.getAttribute('open');
      await button.click({ timeout: 3000 });
      await section.getByText('Copied.', { exact: true }).waitFor();
      assert.equal(await page.evaluate(() => navigator.clipboard.readText()), groupCommand);
      assert.equal(await section.getAttribute('open'), open);
    }

    await page.getByRole('button', { name: 'Filter', exact: true }).click();
    // The form loads a new page. Wait for its handlers before opening the folder.
    await page.waitForURL(url => url.searchParams.get('machine') === local);
    // Focus Copy in the same task that opens Done, before its queued toggle.
    await folders.locator('[data-group="done"]').evaluate(link => {
      const group = document.querySelector('#inbox > [data-group="done"]');
      group.addEventListener('toggle', () => { window.doneToggled = true; }, { once: true });
      link.click();
      group.querySelector('summary button').focus();
    });
    await page.waitForFunction(() => window.doneToggled);
    await page.waitForURL(url => url.searchParams.get('section') === 'done');
    const done = page.locator('#inbox > [data-group="done"]');
    const button = done.getByRole('button', { name: /^Copy CLI command/ });
    assert.equal(await button.evaluate(el => el === document.activeElement), true);
    await page.keyboard.press('Space');
    await done.getByText('Copied.', { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), 'thirdshift status --group done --local');
    assert.equal(await done.getAttribute('open'), '');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);

    await page.evaluate(() => Object.defineProperty(navigator, 'clipboard', { value: undefined }));
    await button.click();
    const dialog = page.getByRole('dialog', { name: 'Inbox information' });
    await dialog.waitFor();
    assert.equal(await dialog.locator('textarea').inputValue(), 'thirdshift status --group done --local');
    await page.keyboard.press('Escape');
    await dialog.waitFor({ state: 'hidden' });
  }
});

test('a group toggle delivered late keeps focus on the group copy button', async t => {
  const page = await pageFor(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  await page.goto(origin);
  const done = page.locator('#inbox > [data-group="done"]');
  assert.equal(await done.getAttribute('open'), null);
  // Opening a folder queues the group's native toggle event. Model a renderer
  // that runs the next focus first by holding the event until after it.
  await page.evaluate(() => {
    const group = document.querySelector('#inbox > [data-group="done"]');
    window.addEventListener('toggle', function hold(event) {
      if (event.target !== group) return;
      event.stopImmediatePropagation();
      window.removeEventListener('toggle', hold, true);
      window.deliverToggle = () => group.dispatchEvent(new Event('toggle'));
    }, true);
  });
  await folder(page, 'done').click();
  await page.waitForFunction(() => window.deliverToggle);
  const button = done.getByRole('button', { name: 'Copy CLI command for Done' });
  await button.focus();
  await page.evaluate(() => window.deliverToggle());
  assert.equal(await button.evaluate(node => node === document.activeElement), true);
  await page.keyboard.press('Space');
  await done.getByText('Copied.', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), 'thirdshift status --group done');
  assert.equal(await done.getAttribute('open'), '');
});

test('Inbox group copy confirmation survives a live refresh and then clears', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const fixture = JSON.parse(original);
  const page = await pageFor(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  await freezeCopyClock(page);
  await page.goto(origin);
  const group = page.locator('#inbox > [data-group="needs you"]');
  const copy = group.getByRole('button', { name: 'Copy CLI command for Needs you' });
  await copy.click();
  const status = group.locator('.group-copy [role="status"]');
  await status.filter({ hasText: /^Copied\.$/ }).waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), 'thirdshift status --group needs-you');

  try {
    await page.clock.fastForward(1500);
    fixture.issue.title = 'Command refreshed after copying the group CLI';
    await replaceRecord(path, JSON.stringify(fixture));
    await group.getByText(fixture.issue.title, { exact: true }).waitFor();
    assert.equal(await status.textContent(), 'Copied.');
    await page.clock.fastForward(2000);
    assert.equal(await status.textContent(), '');
  } finally {
    await replaceRecord(path, original);
  }
});

test('Inbox group headings fold independently by pointer and keyboard on desktop and phone', async t => {
  for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
    const page = await pageFor(t, { viewport });
    await page.goto(origin);
    const needs = page.locator('#inbox > [data-group="needs you"]');
    const ready = page.locator('#inbox > [data-group="ready for review"]');
    const heading = needs.locator(':scope > summary');
    await heading.waitFor();
    assert.equal(await needs.getAttribute('open'), '');
    assert.equal(await ready.getAttribute('open'), '');
    await heading.getByRole('heading', { name: /^Needs you \d+$/, level: 3 }).waitFor();
    const count = await heading.locator('.count').textContent();
    await heading.click();
    await needs.locator(':scope > .commands').waitFor({ state: 'hidden' });
    assert.equal(await heading.locator('.count').textContent(), count);
    assert.equal(await ready.getAttribute('open'), '');
    await heading.focus();
    await page.keyboard.press('Enter');
    await needs.locator(':scope > .commands').waitFor({ state: 'visible' });
    await page.keyboard.press('Space');
    await needs.locator(':scope > .commands').waitFor({ state: 'hidden' });
    await page.keyboard.press('j');
    await ready.locator(':scope > summary.is-selected').waitFor();
    await page.keyboard.press('Space');
    await page.waitForFunction(() => !document.querySelector('#inbox > [data-group="ready for review"]').open);
    assert.equal(await needs.getAttribute('open'), null);
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('#inbox > [data-group="ready for review"]').open);
    await page.reload();
    await needs.locator(':scope > .commands').waitFor({ state: 'hidden' });
    assert.equal(await ready.getAttribute('open'), '');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    for (const family of ['focus', 'plain', 'press', 'signal', 'garden', 'factory']) {
      for (const mode of ['light', 'dark']) {
        await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, `${family}-${mode}`);
        await heading.click();
        await needs.locator(':scope > .commands').waitFor({ state: 'visible' });
        await heading.click();
        await needs.locator(':scope > .commands').waitFor({ state: 'hidden' });
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${family}-${mode}`);
      }
    }
  }
});

test('Inbox group choices survive reload before the native toggle event', async t => {
  for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
    await t.test(`${viewport.width}px`, async t => {
      const page = await pageFor(t, { viewport });
      await page.goto(origin);
      const ready = page.locator('#inbox > [data-group="ready for review"]');
      const needs = page.locator('#inbox > [data-group="needs you"]');
      await ready.locator(':scope > summary').click();
      // Start with a saved, folded group before racing its next toggle.
      await page.waitForFunction(() => JSON.parse(localStorage.getItem('thirdshift:console:folds'))?.['ready for review'] === false);
      await page.reload();
      assert.equal(await ready.getAttribute('open'), null);
      await page.evaluate(() => {
        const group = document.querySelector('#inbox > [data-group="ready for review"]');
        // Model navigation discarding the queued event, regardless of whether
        // this renderer would otherwise deliver it before leaving the page.
        window.addEventListener('toggle', event => {
          if (event.target === group) event.stopImmediatePropagation();
        }, true);
        // Mutation observers run before the queued native toggle event.
        const observer = new MutationObserver(() => {
          observer.disconnect();
          location.reload();
        });
        observer.observe(group, { attributes: true, attributeFilter: ['open'] });
      });
      await ready.locator(':scope > summary').focus();
      await Promise.all([page.waitForNavigation(), page.keyboard.press('Enter')]);
      assert.equal(await ready.getAttribute('open'), '');
      assert.equal(await needs.getAttribute('open'), '');
    });
  }
});

test('reloading another Console tab preserves the newer Inbox group choice', async t => {
  for (const path of ['/', '/resources']) {
    await t.test(path, async t => {
      const inbox = await pageFor(t);
      await inbox.goto(origin);
      const other = await inbox.context().newPage();
      await other.goto(`${origin}${path}`);
      const ready = inbox.locator('#inbox > [data-group="ready for review"]');
      await ready.locator(':scope > summary').click();
      await inbox.waitForFunction(() => JSON.parse(localStorage.getItem('thirdshift:console:folds'))?.['ready for review'] === false);
      await other.reload();
      assert.equal(await inbox.evaluate(() => JSON.parse(localStorage.getItem('thirdshift:console:folds'))?.['ready for review']), false);
      await inbox.reload();
      await ready.locator(':scope > .commands').waitFor({ state: 'hidden' });
    });
  }
});

test('folded Inbox groups keep live counts and choices through folders, hiding and reloads', async t => {
  const page = await pageFor(t);
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const config = join(home, '.thirdshift/config.toml');
  const original = await readFile(path, 'utf8');
  const originalConfig = await readFile(config, 'utf8');
  await page.goto(origin);
  const needs = page.locator('#inbox > [data-group="needs you"]');
  const ready = page.locator('#inbox > [data-group="ready for review"]');
  const done = page.locator('#inbox > [data-group="done"]');
  const count = Number(await needs.locator(':scope > summary .count').textContent());
  const active = await page.locator('.active-runs strong').textContent();
  try {
    await needs.locator('summary').click();
    await ready.locator('summary').click();
    await folder(page, 'done').click();
    await done.locator('summary').click();
    await folder(page, 'overview').click();
    await page.locator('.is-selected').waitFor({ state: 'visible' });
    await needs.locator(':scope > .commands').waitFor({ state: 'hidden' });
    const fixture = JSON.parse(original);
    fixture.outcome = 'merged';
    await replaceRecord(path, JSON.stringify(fixture));
    await page.waitForFunction(expected => document.querySelector('#inbox > [data-group="needs you"] > summary .count').textContent === String(expected), count - 1);
    assert.equal(await needs.getAttribute('open'), null);
    assert.equal(await ready.getAttribute('open'), null);
    assert.equal(await page.locator('.active-runs strong').textContent(), active);
    await folder(page, 'done').click();
    await done.locator(':scope > .commands').waitFor({ state: 'hidden' });
    await page.locator('.is-selected').waitFor({ state: 'visible' });
    await page.reload();
    await done.locator(':scope > .commands').waitFor({ state: 'hidden' });
    await writeFile(config, originalConfig + 'hidden_sections = ["needs-you"]\n');
    await folder(page, 'needs you').waitFor({ state: 'hidden' });
    await writeFile(config, originalConfig);
    await folder(page, 'needs you').waitFor({ state: 'visible' });
    await folder(page, 'overview').click();
    await needs.locator(':scope > summary').waitFor({ state: 'visible' });
    assert.equal(await needs.getAttribute('open'), null);
    assert.equal(await ready.getAttribute('open'), null);
    assert.equal(await page.locator('#inbox > [data-group="landing"]').getAttribute('open'), '');
  } finally {
    await replaceRecord(path, original);
    await writeFile(config, originalConfig);
  }
});

test('Done and Resolved explain themselves on a phone, empty or populated, through live refresh', async t => {
  const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const help = group => page.locator(`#inbox > [data-group="${group}"] > .section-help`);
  const fits = async group => {
    const box = await help(group).boundingBox();
    assert.ok(box.x >= 0 && box.x + box.width <= 390, JSON.stringify(box));
    assert.equal(await help(group).evaluate(node => node.scrollWidth <= node.clientWidth), true);
  };
  try {
    await page.goto(`${origin}/?section=resolved`);
    await help('resolved').waitFor({ state: 'visible' });
    assert.match(await help('resolved').textContent(), /^Older Commands with nothing waiting for you/);
    await fits('resolved');
    await page.goto(`${origin}/?section=done`);
    const done = page.locator('#inbox > [data-group="done"]');
    const count = Number(await done.locator(':scope > summary .count').textContent());
    await help('done').waitFor({ state: 'visible' });
    await fits('done');
    const fixture = JSON.parse(original);
    fixture.outcome = 'merged';
    await replaceRecord(path, JSON.stringify(fixture));
    await page.waitForFunction(expected => document.querySelector('#inbox > [data-group="done"] > summary .count').textContent === String(expected), count + 1);
    await help('done').waitFor({ state: 'visible' });
    assert.equal(await help('done').textContent(), 'Ended within the last 24 hours, with nothing waiting for you.');
    await fits('done');
  } finally {
    await replaceRecord(path, original);
  }
});

test('every Inbox section folder has a native disclosure without JavaScript', async t => {
  const page = await pageFor(t, { javaScriptEnabled: false, viewport: { width: 390, height: 844 } });
  await page.goto(origin);
  for (const group of ['needs you', 'ready for review', 'landing', 'working', 'done', 'resolved']) {
    await folder(page, group).click();
    const section = shownGroup(page);
    const heading = section.locator(':scope > summary');
    await heading.waitFor();
    assert.equal(await section.getAttribute('open'), '');
    await heading.focus();
    await page.keyboard.press('Enter');
    await section.locator(':scope > .commands').waitFor({ state: 'hidden' });
    await page.keyboard.press('Space');
    await page.waitForFunction(() => document.querySelector('#inbox > .group:not([hidden])').open);
  }
});

test('Overview folds Done and Resolved below Working and opens them in place on desktop and phone', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const config = join(home, '.thirdshift/config.toml');
  const original = await readFile(path, 'utf8');
  const originalConfig = await readFile(config, 'utf8');
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const page = await pageFor(t, { viewport });
      await page.goto(`${origin}/?section=overview`);
      const url = page.url();
      const group = name => page.locator(`#inbox > [data-group="${name}"]`);
      const done = group('done');
      const resolved = group('resolved');
      assert.deepEqual(await shownGroups(page), overviewGroups);
      for (const name of overviewGroups) {
        assert.equal(await group(name).getAttribute('open'), ['done', 'resolved'].includes(name) ? null : '', name);
      }
      await done.locator(':scope > summary').getByRole('heading', { name: /^Done \d+$/, level: 3 }).waitFor();
      await resolved.locator(':scope > summary').getByRole('heading', { name: /^Resolved \d+$/, level: 3 }).waitFor();
      // A folded group still counts what finishes while it is closed.
      const count = Number(await done.locator(':scope > summary .count').textContent());
      const fixture = JSON.parse(original);
      fixture.outcome = 'merged';
      await replaceRecord(path, JSON.stringify(fixture));
      await page.waitForFunction(expected => document.querySelector('#inbox > [data-group="done"] > summary .count').textContent === String(expected), count + 1);
      assert.equal(await done.getAttribute('open'), null);
      // Pointer and keyboard open them in place.
      await done.locator(':scope > summary').click();
      await done.locator(':scope > .commands > .command').first().waitFor({ state: 'visible' });
      await resolved.locator(':scope > summary').focus();
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => document.querySelector('#inbox > [data-group="resolved"]').open);
      await resolved.locator(':scope > .empty, :scope > .commands > .command').first().waitFor({ state: 'visible' });
      assert.equal(page.url(), url);
      assert.deepEqual(await shownGroups(page), overviewGroups);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      await page.keyboard.press('Space');
      await page.waitForFunction(() => !document.querySelector('#inbox > [data-group="resolved"]').open);
      // Choices survive live updates, folders and reloads.
      await replaceRecord(path, original);
      await page.waitForFunction(expected => document.querySelector('#inbox > [data-group="done"] > summary .count').textContent === String(expected), count);
      assert.equal(await done.getAttribute('open'), '');
      await folder(page, 'landing').click();
      await folder(page, 'overview').click();
      assert.equal(await done.getAttribute('open'), '');
      assert.equal(await resolved.getAttribute('open'), null);
      await page.reload();
      assert.equal(await done.getAttribute('open'), '');
      assert.equal(await resolved.getAttribute('open'), null);
      // A section hidden with Sections stays hidden in Overview.
      await writeFile(config, originalConfig + 'hidden_sections = ["done"]\n');
      await done.waitFor({ state: 'hidden' });
      assert.deepEqual(await shownGroups(page), overviewGroups.filter(name => name !== 'done'));
      await writeFile(config, originalConfig);
      await done.waitFor({ state: 'visible' });
    }
  } finally {
    await replaceRecord(path, original);
    await writeFile(config, originalConfig);
  }
});

test('Done and Resolved open in their own folders until this browser folds them', async t => {
  for (const name of ['done', 'resolved']) {
    const page = await pageFor(t);
    // Older Consoles saved every group's state; only a fold was a choice.
    await page.addInitScript(() => {
      if (!localStorage.getItem('thirdshift:console:folds')) {
        localStorage.setItem('thirdshift:console:folded', JSON.stringify({ 'needs you': false, done: true, resolved: true }));
      }
    });
    await page.goto(`${origin}/?section=${name}`);
    const section = page.locator(`#inbox > [data-group="${name}"]`);
    assert.equal(await section.getAttribute('open'), '');
    await folder(page, 'overview').click();
    assert.equal(await section.getAttribute('open'), null);
    assert.equal(await page.locator('#inbox > [data-group="needs you"]').getAttribute('open'), null);
    await folder(page, name).click();
    assert.equal(await section.getAttribute('open'), '');
    await section.locator(':scope > summary').click();
    await page.waitForFunction(group => JSON.parse(localStorage.getItem('thirdshift:console:folds'))?.[group] === false, name);
    await page.goto(`${origin}/?section=${name}`);
    assert.equal(await section.getAttribute('open'), null);
  }
});

test('re-folding Done in Overview leaves its own folder open', async t => {
  const page = await pageFor(t);
  await page.goto(`${origin}/?section=overview`);
  const done = page.locator('#inbox > [data-group="done"]');
  assert.equal(await done.getAttribute('open'), null);
  await done.locator(':scope > summary').click();
  await page.waitForFunction(() => document.querySelector('#inbox > [data-group="done"]').open);
  await done.locator(':scope > summary').click();
  await page.waitForFunction(() => !document.querySelector('#inbox > [data-group="done"]').open);
  await page.locator('#inbox .folders a[data-group="done"]').click();
  assert.equal(await done.getAttribute('open'), '');
  await page.goto(`${origin}/?section=done`);
  assert.equal(await done.getAttribute('open'), '');
});

test('Overview folds Done and Resolved without JavaScript and opens them in place', async t => {
  for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
    const page = await pageFor(t, { javaScriptEnabled: false, viewport });
    await page.goto(`${origin}/?section=overview`);
    assert.deepEqual(await shownGroups(page), overviewGroups);
    for (const name of ['done', 'resolved']) {
      const section = page.locator(`#inbox > [data-group="${name}"]`);
      assert.equal(await section.getAttribute('open'), null);
      await section.locator(':scope > summary').click();
      await page.waitForFunction(group => document.querySelector(`#inbox > [data-group="${group}"]`).open, name);
    }
    assert.equal(page.url(), `${origin}/?section=overview`);
  }
});

async function showDetails(page, row) {
  const group = await row.evaluate(node => node.closest('.group').dataset.group);
  if (await folder(page, group).getAttribute('aria-current') !== 'page') await folder(page, group).click();
  await row.locator(':scope > .row-head > .state').click();
}

test('Command details shows the saved Run notification safely on desktop and phone', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.notification.txt');
  const text = 'Subject: Result <script>\n\nRecommendation:\nhttps://github.com/acme/widgets/issues/7\nReset: 2026-11-18T12:34:56.123Z\n<script>unsafe()</script>\n' + 'long'.repeat(100);
  await writeFile(path, text);
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const page = await pageFor(t, { viewport });
      await page.goto(origin);
      await showDetails(page, page.locator('#inbox .command[data-command*="1-fixture.command.json"]'));
      const notification = page.getByRole('region', { name: 'Run notification', exact: true });
      await notification.waitFor();
      assert.equal(await notification.locator('pre').textContent(), text);
      assert.equal(await notification.locator('script').count(), 0);
      assert.equal(await notification.locator('a').getAttribute('href'), 'https://github.com/acme/widgets/issues/7');
      assert.equal(await notification.evaluate(node => node.scrollWidth > node.clientWidth), false);
    }
  } finally { await rm(path, { force: true }); }
});

test('Command details shows recent Command output and follows new output on desktop and phone', async t => {
  const log = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.log');
  const original = await readFile(log, 'utf8');
  try {
    for (const width of [1280, 390]) {
      await writeFile(log, 'Old output\n' + 'Earlier progress\n'.repeat(1000)
        + 'Checking CI\nWaiting for checks\nStill waiting\nChecks complete\nLatest <script>unsafe()</script>\n');
      const page = await pageFor(t, { viewport: { width, height: 844 } });
      await page.goto(origin);
      await showDetails(page, page.locator('#inbox .command').filter({
        has: page.locator(':scope > .row-head > .subject', { hasText: /^acme\/widgets#1$/ })
      }));
      const preview = page.getByRole('region', { name: 'Recent Command output', exact: true });
      await preview.waitFor();
      assert.match(await preview.textContent(), /Latest <script>unsafe\(\)<\/script>/);
      assert.equal(await preview.locator('pre').textContent(),
        'Checking CI\nWaiting for checks\nStill waiting\nChecks complete\nLatest <script>unsafe()</script>');
      assert.equal(await preview.locator('script').count(), 0);
      assert.equal(await preview.evaluate(el => el.scrollWidth <= el.clientWidth), true);
      await appendFile(log, 'New progress ' + 'x'.repeat(500) + '\n');
      await preview.getByText('New progress ', { exact: false }).waitFor();
      assert.equal(await preview.locator('pre').evaluate(el => el.textContent.split('\n').length), 5);
      assert.equal(await preview.evaluate(el => el.scrollWidth <= el.clientWidth), true);
      assert.equal(await preview.locator('pre').evaluate(el =>
        el.scrollHeight - el.scrollTop <= el.clientHeight + 1), true);
      await page.getByRole('link', { name: 'Full Command log', exact: true }).click();
      await page.locator('#log-content').getByText(/Old output/).waitFor();
      await page.close();
    }
  } finally {
    await writeFile(log, original);
  }
});

test('Command details opens with the Inbox subject and full title above its actions', async t => {
  for (const width of [1280, 390]) {
    const page = await pageFor(t, { viewport: { width, height: 844 } });
    await page.goto(origin);
    const row = page.locator('#inbox > [data-group="needs you"] .command').first();
    const subject = await row.locator(':scope > .row-head > .subject').textContent();
    const title = await row.locator(':scope > .row-head > .issue-title').textContent();
    await showDetails(page, row);
    const pane = page.getByRole('region', { name: 'Command details', exact: true });
    const heading = pane.getByRole('heading', { level: 2 });
    await heading.getByText(title, { exact: true }).waitFor();
    assert.equal(await heading.getByRole('link').textContent(), subject);
    assert.equal(await heading.getByRole('link').getAttribute('href'),
      await row.locator(':scope > .row-head > .subject a').getAttribute('href'));
    assert.equal(await heading.textContent(), `${subject} ${title}`);
    assert.equal(await heading.locator('script').count(), 0);
    assert.equal(await pane.getByRole('link', { name: /^Issue #/ }).count(), 0);
    assert.equal(await heading.evaluate(el => Boolean(el.compareDocumentPosition(
      el.parentElement.querySelector('form[data-dismiss]')) & Node.DOCUMENT_POSITION_FOLLOWING)), true);
    // A live refresh replaces the pane, so look the title up and measure it in one step.
    const wrapped = await page.evaluate(() => {
      const el = document.querySelector('#peek-content > section[aria-label="Command details"] h2 span');
      return {
        height: el.getBoundingClientRect().height,
        lineHeight: parseFloat(getComputedStyle(el).lineHeight),
        fits: el.scrollWidth <= el.clientWidth,
        whiteSpace: getComputedStyle(el).whiteSpace,
      };
    });
    assert.ok(wrapped.height > wrapped.lineHeight, JSON.stringify({ width, wrapped }));
    assert.equal(wrapped.fits, true);
    assert.equal(wrapped.whiteSpace, 'normal');
    await page.close();
  }
});

test('Command details shows the full failure reason below its heading on desktop and phone', async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const fixture = JSON.parse(original);
  const cause = 'codex exited 1: Selected model is at capacity. Please try a different model. See https://example.test/status <script>unsafe</script>';
  fixture.cause = cause;
  try {
    await replaceRecord(path, JSON.stringify(fixture));
    for (const width of [1280, 390]) {
      const page = await pageFor(t, { viewport: { width, height: 844 } });
      await page.goto(`${origin}/?section=needs-you`);
      const row = page.locator('#inbox .command').filter({
        has: page.locator('.subject a[href="https://github.com/acme/widgets/issues/1"]'),
      });
      await showDetails(page, row);
      const pane = page.getByRole('region', { name: 'Command details', exact: true });
      const reason = pane.locator('h2 + .peek-failure');
      await reason.waitFor();
      assert.equal(await reason.textContent(), `Failed: ${cause}`);
      assert.equal(await reason.getByRole('link').getAttribute('href'), 'https://example.test/status');
      assert.equal(await reason.locator('script, details').count(), 0);
      assert.equal(await reason.evaluate(el => Boolean(el.compareDocumentPosition(
        el.parentElement.querySelector('form[data-dismiss]')) & Node.DOCUMENT_POSITION_FOLLOWING)), true);
      const fits = await reason.evaluate(el => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight);
      assert.equal(fits, true, `full failure reason fits at width ${width}`);
      await page.close();
    }
  } finally { await replaceRecord(path, original); }
});

test('inline Dismiss leaves Needs you without opening details and offers Undo on a phone', async t => {
  const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
  await page.goto(origin);
  const waiting = '#inbox > [data-group="needs you"] .command';
  const row = page.locator(waiting).first();
  const command = await row.getAttribute('data-command');
  const subject = await row.locator(':scope > .row-head > .subject').textContent();
  const count = await page.locator(waiting).count();
  await row.getByRole('button', { name: 'Dismiss', exact: true }).click();
  await page.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count - 1, { waiting, count });
  assert.equal(await page.locator('#peek').isVisible(), false);
  const notice = page.locator('#dismissal-notices > [role="status"]').filter({ hasText: `Dismissed ${subject}` });
  await notice.waitFor();
  assert.equal(await notice.locator('[name="command"]').inputValue(), command);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await notice.getByRole('button', { name: 'Undo', exact: true }).click();
  await page.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count, { waiting, count });
  await notice.waitFor({ state: 'detached' });
  assert.equal(await page.locator('#peek').isVisible(), false);
});

test('j then d dismisses and selects the next row, respecting typing, dialogs and modifiers', async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  const rows = page.locator('#inbox > [data-group="needs you"] .command');
  const count = await rows.count();
  const next = await rows.nth(1).getAttribute('data-command');
  await page.keyboard.press('j');
  await page.keyboard.press('j');
  const command = await page.locator('.command[aria-current="true"]').getAttribute('data-command');
  for (const key of ['Control+d', 'Meta+d', 'Alt+d', 'Shift+d']) await page.keyboard.press(key);
  await page.keyboard.press('?');
  await page.locator('#keys[open]').waitFor();
  assert.equal(await page.locator('#keys dt').getByText('d', { exact: true }).count(), 1);
  await page.keyboard.press('d');
  await page.keyboard.press('Escape');
  await page.keyboard.press('Shift+T');
  await page.locator('#themes[open]').waitFor();
  await page.getByRole('button', { name: 'Make a Theme from this' }).click();
  await page.waitForFunction(() => document.querySelector('#theme-document').value.includes('"tokens"'));
  await page.locator('#theme-document').fill('typing ');
  await page.locator('#theme-document').press('d');
  assert.equal(await page.locator('#theme-document').inputValue(), 'typing d');
  await page.getByRole('button', { name: 'Close Themes' }).click();
  assert.equal(await rows.count(), count);
  await rows.first().focus();
  await page.keyboard.press('d');
  await page.waitForFunction(next => document.querySelector('.command[aria-current="true"]')?.dataset.command === next, next);
  await page.waitForFunction(count => document.querySelectorAll('#inbox > [data-group="needs you"] .command').length === count - 1, count);
  assert.equal(await page.locator('#peek').isVisible(), false);
  await folder(page, 'done').click();
  const doneRow = page.locator(`#inbox > [data-group="done"] .command[data-command="${command}"]`);
  await doneRow.focus();
  assert.equal(await doneRow.getByRole('button', { name: 'Dismiss', exact: true }).count(), 0);
  await page.keyboard.press('d');
  assert.equal(await page.locator('#dismissal-notices form').count(), 1);
  await page.locator('#dismissal-notices').getByRole('button', { name: 'Undo', exact: true }).click();
  await folder(page, 'needs you').click();
  await page.waitForFunction(count => document.querySelectorAll('#inbox > [data-group="needs you"] .command').length === count, count);
});

test('inline Dismiss and notice Undo keep pending and error feedback through live updates and retry', async t => {
  const page = await pageFor(t);
  await page.clock.install();
  await page.goto(origin);
  const row = page.locator('#inbox > [data-group="needs you"] .command').first();
  await showDetails(page, row);
  const form = row.locator(':scope > .row-head form[data-dismiss]');
  const recordPath = await form.locator('[name="command"]').inputValue();
  const original = await readFile(recordPath, 'utf8');
  await page.route(`${origin}/dismiss`, route => route.fulfill({ status: 409, body: 'Please retry Dismiss' }));
  try {
    await form.getByRole('button', { name: 'Dismiss', exact: true }).click();
    await form.getByText('Could not save the dismissal: Please retry Dismiss', { exact: true }).waitFor();
    assert.equal(await form.locator('button').isEnabled(), true);
    assert.equal(await page.locator('#dismissal-notices form').count(), 0);
    await page.unrouteAll({ behavior: 'wait' });
    await form.getByRole('button', { name: 'Dismiss', exact: true }).click();
    const notice = page.locator('#dismissal-notices > [role="status"]');
    await notice.waitFor();
    await page.locator('#peek-content').getByRole('button', { name: 'Undo', exact: true }).waitFor();
    await page.route(`${origin}/dismiss/undo`, route => route.fulfill({ status: 409, body: 'Please retry Undo' }));
    await notice.getByRole('button', { name: 'Undo', exact: true }).click();
    await notice.getByText('Could not save the dismissal: Please retry Undo', { exact: true }).waitFor();
    await page.mouse.move(0, 0);
    await page.clock.fastForward(30000);
    assert.equal(await notice.isVisible(), true);
    assert.equal(await notice.locator('button').isEnabled(), true);
    await page.unrouteAll({ behavior: 'wait' });
    let release;
    const held = new Promise(resolve => { release = resolve; });
    let requests = 0;
    await page.route(`${origin}/dismiss/undo`, async route => {
      requests++;
      await held;
      await route.continue();
    });
    try {
      await notice.getByRole('button', { name: 'Undo', exact: true }).click();
      await notice.getByText('Taking back dismissal…', { exact: true }).waitFor();
      assert.equal(await notice.locator('button').isDisabled(), true);
      const updated = JSON.parse(original);
      updated.cause = 'Live refresh while notice Undo is pending';
      await replaceRecord(recordPath, JSON.stringify(updated));
      await page.locator('#peek-content').getByText(updated.cause, { exact: true }).waitFor();
      assert.equal(await notice.locator('button').isDisabled(), true);
      await notice.locator('form').evaluate(form => form.requestSubmit());
      release();
      await notice.waitFor({ state: 'detached' });
      await page.locator('#peek-content').getByRole('button', { name: 'Dismiss', exact: true }).waitFor();
      assert.equal(requests, 1);
    } finally { release(); }
  } finally {
    await page.unrouteAll({ behavior: 'wait' });
    await replaceRecord(recordPath, original);
  }
});

test('inline Dismiss removes the row before the request settles and restores it on failure', async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  const waiting = '#inbox > [data-group="needs you"] .command';
  const rows = page.locator(waiting);
  const count = await rows.count();
  const row = rows.first();
  const command = await row.getAttribute('data-command');
  const nextCommand = await rows.nth(1).getAttribute('data-command');
  const secondPath = await rows.nth(1).locator(':scope > .row-head form[data-dismiss] [name="command"]').inputValue();
  const secondOriginal = await readFile(secondPath, 'utf8');
  let release;
  const held = new Promise(resolve => { release = resolve; });
  await page.route(`${origin}/dismiss`, async route => {
    await held;
    await route.continue();
  });
  try {
    await row.getByRole('button', { name: 'Dismiss', exact: true }).click();
    await page.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count - 1, { waiting, count });
    assert.equal(await page.locator(`${waiting}[data-command="${command}"]`).count(), 0);
    await page.waitForFunction(next => document.querySelector('.command[aria-current="true"]')?.dataset.command === next, nextCommand);
    // A live refresh landing while the request is held must not resurrect the row.
    const updated = JSON.parse(secondOriginal);
    updated.cause = 'Live refresh while Dismiss is held';
    await replaceRecord(secondPath, JSON.stringify(updated));
    await page.waitForFunction(() => document.body.textContent.includes('Live refresh while Dismiss is held'));
    assert.equal(await page.locator(`${waiting}[data-command="${command}"]`).count(), 0);
    release();
    const notice = page.locator('#dismissal-notices > [role="status"]').filter({ hasText: 'Dismissed' });
    await notice.waitFor();
    await page.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count - 1, { waiting, count });
    await page.locator(`#inbox > [data-group="done"] .command[data-command="${command}"]`).waitFor({ state: 'attached' });
    assert.equal(await page.locator(`#inbox > [data-group="done"] .command[data-command="${command}"]`).count(), 1);
    await notice.getByRole('button', { name: 'Undo', exact: true }).click();
    await page.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count, { waiting, count });
  } finally {
    release();
    await page.unrouteAll({ behavior: 'wait' });
    await replaceRecord(secondPath, secondOriginal);
  }
  // A failed save restores the row in place with the error and an enabled button.
  const failedRow = page.locator(`${waiting}[data-command="${command}"]`);
  await failedRow.waitFor();
  await page.route(`${origin}/dismiss`, route => route.fulfill({ status: 409, body: 'Please retry Dismiss' }));
  try {
    await failedRow.getByRole('button', { name: 'Dismiss', exact: true }).click();
    const form = failedRow.locator(':scope > .row-head form[data-dismiss]');
    await form.getByText('Could not save the dismissal: Please retry Dismiss', { exact: true }).waitFor();
    assert.equal(await failedRow.count(), 1);
    assert.equal(await failedRow.evaluate(el => el.nextElementSibling?.dataset.command), nextCommand);
    assert.equal(await form.locator('button').isEnabled(), true);
    assert.equal(await page.locator('#dismissal-notices form').count(), 0);
    assert.equal(await rows.count(), count);
  } finally {
    await page.unrouteAll({ behavior: 'wait' });
  }
});

test('Inbox ignores a pre-Dismiss live response delivered after the saved refresh', { timeout: 20000 }, async t => {
  const page = await pageFor(t);
  const captured = Promise.withResolvers();
  const releaseOld = Promise.withResolvers();
  const releaseNext = Promise.withResolvers();
  let holdingOld = false;
  let holdingNext = false;
  await page.route(url => url.origin === origin && url.pathname === '/', async route => {
    const request = route.request();
    if (request.isNavigationRequest() || request.redirectedFrom()) return route.continue();
    if (!holdingOld) {
      holdingOld = true;
      const response = await route.fetch();
      captured.resolve(await response.text());
      await releaseOld.promise;
      return route.fulfill({ response });
    }
    if (holdingNext) await releaseNext.promise;
    return route.continue();
  });

  let recordPath;
  try {
    await page.goto(origin);
    const row = page.locator('#inbox > [data-group="needs you"] .command').first();
    const command = await row.getAttribute('data-command');
    recordPath = await row.locator(':scope > .row-head form[data-dismiss] [name="command"]').inputValue();
    const waiting = page.locator(`#inbox > [data-group="needs you"] .command[data-command="${command}"]`);
    const done = page.locator(`#inbox > [data-group="done"] .command[data-command="${command}"]`);
    assert.ok((await captured.promise).includes(`data-command="${command}"`));
    await waiting.getByRole('button', { name: 'Dismiss', exact: true }).click();
    await done.waitFor({ state: 'attached' });
    await page.waitForFunction(() => !document.querySelector('#dismissal-notices button').disabled);

    // The queued subscription GET proves the older refresh finished. Hold its
    // response so a later correct render cannot erase a transient reappearance.
    const next = page.waitForRequest(request => request.method() === 'GET' &&
      new URL(request.url()).pathname === '/' && !request.redirectedFrom());
    holdingNext = true;
    releaseOld.resolve();
    await next;
    assert.equal(await waiting.count(), 0, 'the pre-Dismiss Inbox must not restore the saved row');
    assert.equal(await done.count(), 1);
  } finally {
    releaseOld.resolve();
    releaseNext.resolve();
    await page.unrouteAll({ behavior: 'wait' });
    if (recordPath) await rm(recordPath.replace(/\.json$/, '.dismiss.json'), { force: true });
  }
});

test('the Inbox opens with Details closed, and Dismiss works by keyboard from Details beside a clicked row', async t => {
  const page = await pageFor(t);
  const observer = await pageFor(t);
  for (const current of [page, observer]) await current.goto(`${origin}/?page=inbox`);
  const waiting = '#inbox > [data-group="needs you"] .command';
  const row = page.locator(waiting).first();
  const count = await page.locator(waiting).count();
  await page.evaluate(() => { window.sameDocument = true; });
  assert.equal(await page.locator('#peek').isVisible(), false);
  assert.equal(await page.locator('.is-selected').count(), 0);
  await showDetails(page, row);
  assert.equal(await row.getAttribute('aria-current'), 'true');
  const dismiss = page.locator('#peek-content').getByRole('button', { name: 'Dismiss', exact: true });
  await dismiss.waitFor({ timeout: 5000 });
  assert.equal(await page.locator('#peek-content form[data-dismiss] [name="command"]').inputValue(), await row.getAttribute('data-command'));
  await dismiss.focus();
  await page.keyboard.press('Enter');
  for (const current of [page, observer]) {
    await current.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count - 1, { waiting, count });
  }
  assert.equal(await page.evaluate(() => window.sameDocument), true);
  await page.locator('#peek-content').getByRole('button', { name: 'Undo', exact: true }).click();
  await page.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count, { waiting, count });
});

for (const [outcome, group] of [['failed', 'needs you'], ['ready for review', 'ready for review']]) {
  for (const javaScriptEnabled of [false, true]) {
    test(`Inbox row Dismiss works in ${group} ${javaScriptEnabled ? 'with' : 'without'} JavaScript on a phone`, async t => {
      const directory = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
      const recordPath = join(directory, '223-fixture.command.json');
      const fixture = JSON.parse(await readFile(join(directory, '1-fixture.command.json'), 'utf8'));
      fixture.issue = { number: 223, url: 'https://github.com/acme/widgets/issues/223', title: 'Dismiss from the Inbox' };
      fixture.outcome = outcome;
      fixture.cause = null;
      fixture.pull_request = outcome === 'ready for review' ? 'https://github.com/acme/widgets/pull/224' : null;
      await writeFile(recordPath, JSON.stringify(fixture));
      t.after(async () => {
        await rm(recordPath, { force: true });
        await rm(join(directory, '223-fixture.command.dismiss.json'), { force: true });
      });
      const page = await pageFor(t, { javaScriptEnabled, viewport: { width: 390, height: 844 } });
      if (javaScriptEnabled) await page.clock.install();
      await page.goto(`${origin}/?page=inbox`);
      const section = page.locator(`#inbox > [data-group="${group}"]`);
      if (group === 'ready for review') await folder(page, group).click();
      const subjectUrl = group === 'ready for review'
        ? 'https://github.com/acme/widgets/pull/224' : 'https://github.com/acme/widgets/issues/223';
      const row = section.locator('.command').filter({ has: page.locator(`.subject a[href="${subjectUrl}"]`) });
      await row.getByRole('button', { name: 'Dismiss', exact: true }).click();
      if (javaScriptEnabled) {
        await row.waitFor({ state: 'detached' });
        const notice = page.locator('#dismissal-notices > [role="status"]');
        await notice.waitFor();
        await notice.getByRole('button', { name: 'Undo', exact: true }).click();
        await row.waitFor();
        await row.getByRole('button', { name: 'Dismiss', exact: true }).click();
        await row.waitFor({ state: 'detached' });
        await notice.waitFor();
        await page.waitForFunction(() => !document.querySelector('#dismissal-notices button').disabled);
        await page.mouse.move(0, 0);
        await page.clock.fastForward(10001);
        await notice.waitFor({ state: 'detached' });
      } else await page.waitForURL(`${origin}/`);
      assert.equal(await section.locator(`.subject a[href="${subjectUrl}"]`).count(), 0);
      assert.equal(await page.locator('#peek').isVisible(), false);
      await folder(page, 'done').click();
      const dismissed = page.locator('#inbox > [data-group="done"] .command').filter({ has: page.locator('.subject a[href$="/issues/223"]') });
      assert.equal(await dismissed.getByRole('button', { name: 'Dismiss', exact: true }).count(), 0);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      if (javaScriptEnabled) {
        await showDetails(page, dismissed);
        await page.locator('#peek-content').getByRole('button', { name: 'Undo', exact: true }).waitFor();
      } else {
        await dismissed.locator('.peek-link').click();
        await page.getByRole('button', { name: 'Undo', exact: true }).waitFor();
      }
    });
  }
}

test('Dismiss keeps Undo in Command details and updates another open Inbox', async t => {
  const page = await pageFor(t);
  const observer = await pageFor(t);
  for (const current of [page, observer]) await current.goto(origin);
  const waiting = '[data-group="needs you"] .command';
  const count = await page.locator(waiting).count();
  await showDetails(page, page.locator(waiting).first());
  await page.locator('#peek-content').getByRole('button', { name: 'Dismiss', exact: true }).waitFor();
  await page.evaluate(() => { window.sameDocument = true; });
  await page.locator('#peek-content').getByRole('button', { name: 'Dismiss', exact: true }).click();
  await page.locator('#peek-content').getByRole('button', { name: 'Undo', exact: true }).waitFor({ timeout: 3000 });
  assert.equal(await page.evaluate(() => window.sameDocument), true);
  await observer.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count - 1, { waiting, count });
  assert.match(await page.locator('#peek-content').textContent(), /thirdshift dismiss .* --undo/);
  await page.locator('#peek-content').getByRole('button', { name: 'Undo', exact: true }).click();
  await page.locator('#peek-content').getByRole('button', { name: 'Dismiss', exact: true }).waitFor();
  await observer.waitForFunction(({ waiting, count }) => document.querySelectorAll(waiting).length === count, { waiting, count });
  assert.equal(await page.evaluate(() => window.sameDocument), true);
});

test('Dismiss and Undo show pending feedback through live refresh and prevent duplicate submissions', async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  await showDetails(page, page.locator('#inbox > [data-group="needs you"] .command').first());
  const form = page.locator('#peek-content form[data-dismiss]');
  await form.waitFor();
  const recordPath = await form.locator('[name="command"]').inputValue();
  const original = await readFile(recordPath, 'utf8');
  try {
    for (const [path, label, pending, next] of [
      ['/dismiss', 'Dismiss', 'Dismissing…', 'Undo'],
      ['/dismiss/undo', 'Undo', 'Taking back dismissal…', 'Dismiss']
    ]) {
      let release;
      const held = new Promise(resolve => { release = resolve; });
      let requests = 0;
      await page.route(`${origin}${path}`, async route => {
        requests++;
        await held;
        await route.continue();
      });
      try {
        await page.locator('#peek-content').getByRole('button', { name: label, exact: true }).click();
        await page.waitForFunction(pending => document.querySelector('#peek-content form[data-dismiss] [role="status"]').textContent === pending, pending, { timeout: 2000 });
        assert.equal(await form.locator(':scope > button').isDisabled(), true);
        const updated = JSON.parse(original);
        updated.cause = `Live refresh while ${label} is pending`;
        await replaceRecord(recordPath, JSON.stringify(updated));
        await page.locator('#peek-content').getByText(updated.cause, { exact: true }).waitFor();
        assert.equal(await form.locator(':scope > [role="status"]').textContent(), pending);
        assert.equal(await form.locator(':scope > button').isDisabled(), true);
        // A second submit event must be ignored even if a browser dispatches it directly.
        await form.evaluate(form => form.requestSubmit());
        release();
        await page.locator('#peek-content').getByRole('button', { name: next, exact: true }).waitFor({ timeout: 3000 });
        await page.waitForFunction(() => !document.querySelector('#peek-content form[data-dismiss] button').disabled);
        assert.equal(requests, 1);
      } finally {
        release();
        await page.unrouteAll({ behavior: 'wait' });
      }
    }
  } finally { await replaceRecord(recordPath, original); }
});

test('A failed Dismiss shows the error through live refresh and allows retry', async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  await showDetails(page, page.locator('#inbox > [data-group="needs you"] .command').first());
  const form = page.locator('#peek-content form[data-dismiss]');
  await form.waitFor();
  const recordPath = await form.locator('[name="command"]').inputValue();
  const original = await readFile(recordPath, 'utf8');
  await page.route(`${origin}/dismiss`, route => route.fulfill({ status: 409, body: 'Please try again' }));
  try {
    await page.locator('#peek-content').getByRole('button', { name: 'Dismiss', exact: true }).click();
    const error = 'Could not save the dismissal: Please try again';
    await form.locator(':scope > [role="status"]').getByText(error, { exact: true }).waitFor();
    assert.equal(await form.locator(':scope > button').isEnabled(), true);
    const updated = JSON.parse(original);
    updated.cause = 'Live refresh after failed dismissal';
    await replaceRecord(recordPath, JSON.stringify(updated));
    await page.locator('#peek-content').getByText(updated.cause, { exact: true }).waitFor();
    assert.equal(await form.locator(':scope > [role="status"]').textContent(), error);
    await page.unrouteAll({ behavior: 'wait' });
    await page.locator('#peek-content').getByRole('button', { name: 'Dismiss', exact: true }).click();
    await page.locator('#peek-content').getByRole('button', { name: 'Undo', exact: true }).waitFor();
    await page.waitForFunction(() => !document.querySelector('#peek-content form[data-dismiss] button').disabled);
    assert.equal(await form.locator(':scope > [role="status"]').textContent(), '');
    await page.locator('#peek-content').getByRole('button', { name: 'Undo', exact: true }).click();
    await page.locator('#peek-content').getByRole('button', { name: 'Dismiss', exact: true }).waitFor();
  } finally {
    await page.unrouteAll({ behavior: 'wait' });
    await replaceRecord(recordPath, original);
  }
});

test("Shift+T switches all built-in Themes and saves hidden sections across browsers", async t => {
  const page = await pageFor(t);
  const remote = [];
  page.on('request', request => { if (!request.url().startsWith(origin)) remote.push(request.url()); });
  await page.goto(origin);
  await page.keyboard.press('Shift+T');
  await page.locator('#themes[open]').waitFor({ timeout: 2000 });
  assert.equal(await page.locator('#look-status').textContent(), '');
  try {
    for (const family of ['focus', 'plain', 'press', 'signal', 'garden', 'factory']) {
      for (const mode of ['auto', 'light', 'dark']) {
        const name = `${family}-${mode}`;
        await page.selectOption('#theme-name', name);
        const saved = page.waitForResponse(response => response.url() === `${origin}/theme`);
        await page.getByRole('button', { name: 'Apply Theme', exact: true }).click();
        const response = await saved;
        assert.equal(response.status(), 200, await response.text());
        assert.equal((await response.json()).theme, name);
        await page.waitForFunction(name => document.documentElement.dataset.theme === name, name);
        assert.match(await readFile(join(home, '.thirdshift/config.toml'), 'utf8'), new RegExp(`theme = "${name}"`));
        await page.evaluate(() => document.fonts.ready);
        assert.equal(await page.evaluate(() => [...document.fonts].filter(f => f.status === 'error').length), 0);
      }
    }
    await page.getByRole('button', { name: 'Close Themes' }).click();
    await page.getByRole('button', { name: 'Sections', exact: true }).click();
    await page.getByLabel('Show Done', { exact: true }).uncheck();
    await page.getByRole('button', { name: 'Save sections' }).click();
    await page.locator('#inbox .folders a[data-group="done"][hidden]').waitFor({ state: 'attached' });
    const other = await pageFor(t);
    await other.goto(origin);
    await other.locator('#inbox .folders a[data-group="done"][hidden]').waitFor({ state: 'attached' });
    assert.equal(await other.locator('html').getAttribute('data-theme'), 'factory-dark');
    assert.deepEqual(remote, [], 'Themes must load fonts and assets locally');
  } finally { await writeFile(join(home, '.thirdshift/config.toml'), '[console]\nport = 0\n'); }
});

function contrastRatio(a, b) {
  const luminance = rgb => rgb.map(v => v / 255).map(v => v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4).reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
  const first = luminance(a), second = luminance(b);
  return (Math.max(first, second) + .05) / (Math.min(first, second) + .05);
}

function renderedTextColors(root) {
  const rgb = color => color.match(/[\d.]+/g).slice(0, 3).map(Number);
  const texts = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const pairs = [];
  while (texts.nextNode()) {
    const node = texts.currentNode;
    const label = node.textContent.trim();
    if (!label) continue;
    const range = document.createRange();
    range.selectNode(node);
    const bounds = range.getBoundingClientRect();
    if (!bounds.width || !bounds.height) continue;
    const style = getComputedStyle(node.parentElement);
    let surface = node.parentElement;
    while (surface && getComputedStyle(surface).backgroundColor === 'rgba(0, 0, 0, 0)') surface = surface.parentElement;
    if (!surface) continue;
    pairs.push({
      name: `rendered ${label.slice(0, 30)}`,
      text: rgb(style.color),
      background: rgb(getComputedStyle(surface).backgroundColor),
    });
  }
  return pairs;
}

test("every built-in Theme text pair meets AA in both system modes, including solid tags", async t => {
  const page = await pageFor(t);
  const failures = [];
  const { APCAcontrast, sRGBtoY } = await import('apca-w3');
  await page.goto(origin);
  const backgrounds = { focus: ['rgb(247, 247, 245)', 'rgb(18, 18, 20)'], plain: ['rgb(252, 252, 251)', 'rgb(17, 18, 20)'], press: ['rgb(232, 230, 225)', 'rgb(10, 10, 10)'], signal: ['rgb(250, 250, 250)', 'rgb(17, 19, 21)'], garden: ['rgb(246, 240, 225)', 'rgb(22, 26, 20)'], factory: ['rgb(227, 230, 232)', 'rgb(28, 29, 31)'] };
  for (const family of ['focus', 'plain', 'press', 'signal', 'garden', 'factory']) {
    for (const mode of ['auto', 'light', 'dark']) {
      for (const system of ['light', 'dark']) {
        await page.emulateMedia({ colorScheme: system });
        const theme = `${family}-${mode}`;
        const { pairs, background } = await page.evaluate(theme => {
          document.documentElement.dataset.theme = theme;
          const probe = document.createElement('span');
          document.body.append(probe);
          const color = token => {
            probe.style.color = `var(--${token})`;
            return getComputedStyle(probe).color.match(/[\d.]+/g).slice(0, 3).map(Number);
          };
          const pairs = [];
          for (const background of ['bg', 'panel', 'panel-2', 'sel-bg']) {
            for (const text of ['text', 'head', 'dim', 'link', 'urgent-text', 'look-text', 'working-text', 'ready-text']) {
              pairs.push({ name: `${text} on ${background}`, text: color(text), background: color(background) });
            }
          }
          for (const state of ['urgent', 'look', 'working', 'landing', 'ready', 'done']) {
            pairs.push({ name: `on-${state}`, text: color(`on-${state}`), background: color(state) });
          }
          probe.remove();
          return { pairs, background: getComputedStyle(document.body).backgroundColor };
        }, theme);
        const rendered = await page.locator('body').evaluate(renderedTextColors);
        assert.equal(background, backgrounds[family][(mode === 'auto' ? system : mode) === 'dark' ? 1 : 0], `${theme} must respect the chosen mode on ${system}`);
        for (const pair of [...pairs, ...rendered]) {
          const ratio = contrastRatio(pair.text, pair.background);
          if (ratio < 4.5) failures.push(`${theme} (${system}): ${pair.name} = ${ratio}`);
          if (family === 'focus' && !pair.name.startsWith('on-')) {
            assert.ok(Math.abs(APCAcontrast(sRGBtoY(pair.text), sRGBtoY(pair.background))) >= 45, `${theme}: ${pair.name} below APCA Lc 45`);
          }
          if (pair.name.startsWith('on-')) {
            const best = Math.max(contrastRatio([0, 0, 0], pair.background), contrastRatio([255, 255, 255], pair.background));
            assert.equal(ratio, best, `${theme}: ${pair.name} must use the better black or white`);
          }
        }
      }
    }
  }
  assert.deepEqual(failures, []);
  assert.equal(await page.evaluate(() => document.getAnimations().length), 0, 'idle Commands must not animate');
});

test("Inbox folders load only their own resources and fit a 390 px phone", async t => {
  const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
  const remote = [], errors = [];
  page.on("request", request => { if (!request.url().startsWith(origin)) remote.push(request.url()); });
  page.on("pageerror", error => errors.push(error.message));
  const response = await page.goto(origin);
  assert.equal(response.status(), 200);
  await page.evaluate(() => document.fonts.ready);
  assert.deepEqual(await shownGroups(page), overviewGroups);
  assert.equal(await page.locator('#peek').isVisible(), false, 'a phone opens Details only on a tap');
  assert.match(await page.locator(".plan").first().textContent(), /Ticket #98 · waiting on #97/);
  assert.equal(await page.locator('.command .state').first().textContent(), "Failed");
  assert.equal(await page.locator(".command script").count(), 0);
  for (const link of await page.locator("#inbox .folders a:not([hidden])").all()) {
    await link.click();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  }
  assert.deepEqual(remote, []);
  assert.deepEqual(errors, []);
  assert.equal(await page.evaluate(() => document.fonts.check('14px "IBM Plex Sans"') && document.fonts.check('12px "IBM Plex Mono"')), true);
});

test("finish information is visible without JavaScript on a narrow phone", async t => {
  const page = await pageFor(t, { javaScriptEnabled: false, viewport: { width: 320, height: 844 } });
  await page.goto(origin);
  const age = page.locator('[data-group="needs you"] .command > .row-head > .age').first();
  assert.equal(await age.isVisible(), true);
  assert.match(await age.innerText(), /^Ended \d{4}-\d\d-\d\d \d\d:\d\d [A-Z][A-Za-z0-9+:-]* · \d+ (sec|min|hr \d+ min) ago$/);
  assert.ok(Number.isFinite(Date.parse(await age.locator('time').getAttribute('datetime'))));
  const box = await age.boundingBox();
  assert.ok(box.x >= 0 && box.x + box.width <= 320, JSON.stringify(box));
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  assert.equal(await page.locator('.command .peek-link').first().isVisible(), true);
});

test("existing refresh advances finish age while keeping its recorded instant", async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/71-fixture.command.json');
  const end = new Date(Date.now() - 55000).toISOString();
  const fixture = JSON.parse(await readFile(join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json'), 'utf8'));
  fixture.issue = { number: 71, url: 'https://github.com/acme/widgets/issues/71', title: 'Finish refresh fixture' };
  fixture.started_at = new Date(Date.parse(end) - 140 * 60000).toISOString();
  fixture.ended_at = end;
  fixture.cause = 'finish refresh fixture';
  await replaceRecord(path, JSON.stringify(fixture));
  t.after(() => rm(path, { force: true }));
  const page = await pageFor(t);
  await page.goto(origin);
  const row = page.locator('.command').filter({ has: page.locator('a[href="https://github.com/acme/widgets/issues/71"]') });
  const time = row.locator('time');
  assert.equal(await time.getAttribute('datetime'), end);
  assert.match(await row.locator('.age').textContent(), /\d+ sec ago$/);
  const absolute = await time.textContent();
  // Cross the server's minute boundary, then wake the ordinary filesystem refresh.
  await page.waitForTimeout(Math.max(0, Date.parse(end) + 61000 - Date.now()));
  await appendFile(join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.log'), 'Refresh finish age\n');
  await page.waitForFunction(() => [...document.querySelectorAll('.command')].some(row =>
    row.querySelector('a[href="https://github.com/acme/widgets/issues/71"]') && row.querySelector('.age')?.textContent.includes('1 min ago')));
  assert.equal(await time.getAttribute('datetime'), end);
  assert.equal(await time.textContent(), absolute);
  await page.reload();
  assert.match(await row.locator('.age').textContent(), /1 min ago$/);
  assert.equal(await time.getAttribute('datetime'), end);
});

test("every section folder fits above the fold on a 14 inch laptop and a busy Needs you never scrolls inside itself", async t => {
  const page = await pageFor(t, { viewport: { width: 1440, height: 900 } });
  await page.goto(origin);
  await page.evaluate(() => document.fonts.ready);
  const rows = page.locator('#inbox > [data-group="needs you"]:not([hidden]) > .commands > .command');
  assert.equal(await rows.count(), 10);
  for (const row of await rows.all()) {
    assert.ok((await row.boundingBox()).height < 60, 'one line per row');
  }
  assert.equal(await page.locator('#inbox .commands').evaluateAll(lists => lists.every(list => list.scrollHeight <= list.clientHeight)), true);
  for (const link of await page.locator("#inbox .folders a").all()) {
    const rect = await link.boundingBox();
    assert.ok(rect.y >= 0 && rect.y + rect.height < 900, `${await link.textContent()}: ${JSON.stringify(rect)}`);
  }
});

test("Run metrics show present and missing signals in details, including at 390 px", async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const complete = {
    outcome: 'merged', repairs: 0, ci_rounds: 2, total_minutes: 12.5,
    unaddressed_findings: { standards: 1, spec: 0, security: 2 },
    stages: [{ name: 'implement', seconds: 750, minutes: 12.5,
      usual_range: { lower_seconds: 600, upper_seconds: 900 }, position: 'within',
      review_findings: { standards: 3, spec: 4 } }]
  };
  const partial = structuredClone(complete);
  partial.total_minutes = null;
  partial.unaddressed_findings.security = null;
  partial.stages[0].usual_range = null;
  partial.stages[0].position = 'too_few_runs';
  partial.stages[0].review_findings.spec = null;
  const fact = (scope, label) => scope.locator('dt').filter({ hasText: new RegExp(`^${label}$`) }).locator('xpath=following-sibling::dd[1]');
  try {
    for (const width of [1440, 390]) {
      const page = await pageFor(t, { viewport: { width, height: 844 } });
      for (const [name, metrics] of [['complete', complete], ['partial', partial], ['older', undefined], ['unfinished', undefined]]) {
        const fixture = JSON.parse(original);
        fixture.kind = 'Run';
        fixture.run_metrics = metrics;
        if (name === 'unfinished') {
          fixture.outcome = null;
          fixture.ended_at = null;
        }
        await replaceRecord(path, JSON.stringify(fixture));
        await page.goto(origin);
        const row = page.locator('.command').filter({ has: page.locator('.subject', { hasText: /^acme\/widgets#1$/ }) });
        await showDetails(page, row);
        const details = page.locator('#peek');
        const shown = fact(details, 'run metrics');
        await shown.waitFor();
        if (name === 'unfinished') {
          assert.equal(await shown.textContent(), 'Missing');
        } else if (name === 'older') {
          assert.equal(await fact(shown, 'outcome').textContent(), 'failed');
          assert.equal(await fact(shown, 'repairs').textContent(), '0');
          assert.equal(await fact(shown, 'ci rounds').textContent(), '0');
          assert.equal(await fact(shown, 'total minutes').textContent(), '0.0');
          assert.equal(await fact(shown, 'unaddressed findings').textContent(), 'Missing');
        } else {
          assert.equal(await fact(shown, 'outcome').textContent(), 'merged');
          assert.equal(await fact(shown, 'repairs').textContent(), '0');
          assert.equal(await fact(shown, 'ci rounds').textContent(), '2');
          assert.equal(await fact(shown, 'total minutes').textContent(), name === 'partial' ? 'Missing' : '12.5');
          const unaddressed = fact(shown, 'unaddressed findings');
          assert.equal(await fact(unaddressed, 'standards').textContent(), '1');
          assert.equal(await fact(unaddressed, 'spec').textContent(), '0');
          assert.equal(await fact(unaddressed, 'security').textContent(), name === 'partial' ? 'Missing' : '2');
          const stages = fact(shown, 'stages');
          assert.equal(await fact(stages, 'name').textContent(), 'implement');
          assert.equal(await fact(stages, 'seconds').textContent(), '750.0');
          assert.equal(await fact(stages, 'minutes').textContent(), '12.5');
          assert.equal(await fact(stages, 'position').textContent(), name === 'partial' ? 'too_few_runs' : 'within');
          if (name === 'partial') assert.equal(await fact(stages, 'usual range').textContent(), 'Missing');
          else {
            assert.equal(await fact(stages, 'lower seconds').textContent(), '600.0');
            assert.equal(await fact(stages, 'upper seconds').textContent(), '900.0');
          }
          const review = fact(stages, 'review findings');
          assert.equal(await fact(review, 'standards').textContent(), '3');
          assert.equal(await fact(review, 'spec').textContent(), name === 'partial' ? 'Missing' : '4');
        }
        if (name !== 'unfinished') assert.equal(await fact(shown, 'confirmed bug origins').textContent(), '0');
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${name} at ${width}px`);
        assert.equal(await details.evaluate(el => el.scrollWidth <= el.clientWidth), true, `${name} details at ${width}px`);
        await page.keyboard.press('Escape');
      }
      await page.close();
    }
  } finally { await replaceRecord(path, original); }
});

test("the Inbox works without JavaScript and Focus auto follows system light and dark", async t => {
  const page = await pageFor(t, { javaScriptEnabled: false, viewport: { width: 390, height: 844 }, colorScheme: "light" });
  await page.goto(origin);
  assert.deepEqual(await shownGroups(page), overviewGroups);
  await folder(page, 'working').click();
  await page.waitForURL('**/?section=working');
  assert.equal(await shownGroup(page).getAttribute('data-group'), 'working');
  await folder(page, 'overview').click();
  assert.deepEqual(await shownGroups(page), overviewGroups);
  assert.equal(await page.evaluate(() => getComputedStyle(document.body).backgroundColor), "rgb(247, 247, 245)");
  await page.emulateMedia({ colorScheme: "dark" });
  assert.equal(await page.evaluate(() => getComputedStyle(document.body).backgroundColor), "rgb(18, 18, 20)");
});

test("idle skipped Passes start folded and can be opened on phones with or without JavaScript", async t => {
  const config = join(home, '.thirdshift/config.toml');
  const activity = join(home, '.thirdshift/logs/acme/widgets/activity.log');
  const ready = join(home, '.thirdshift/logs/acme/widgets/commands/issue/203-fixture.command.json');
  const fired = join(home, '.thirdshift/logs/acme/widgets/pickup.last-fired');
  const fixture = JSON.parse(await readFile(join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json'), 'utf8'));
  Object.assign(fixture, { outcome: 'ready for review', pull_request: 'https://github.com/acme/widgets/pull/203' });
  fixture.issue.number = 203;
  await replaceRecord(ready, JSON.stringify(fixture));
  await writeFile(config, '[console]\nport = 0\nhidden_sections = ["needs-you", "ready-for-review", "landing", "working", "done", "resolved"]\n');
  await writeFile(activity, '2026-01-01 12:00:00 Pickup run skipped: no Ready issue on acme/widgets <script>unsafe</script>\n');
  await writeFile(fired, '2026-01-02T15:04:05Z');
  try {
    for (const javaScriptEnabled of [false, true]) {
      const page = await pageFor(t, { javaScriptEnabled, viewport: { width: 390, height: 844 } });
      const errors = [];
      page.on('pageerror', error => errors.push(error.message));
      await page.goto(origin);
      const notice = page.getByRole('region', { name: 'No running Commands' });
      assert.equal(await notice.isVisible(), true);
      const reason = notice.getByText('Pickup run idle on acme/widgets: no Ready issue', { exact: false });
      await reason.waitFor({ state: 'hidden' });
      const summary = notice.locator('summary').filter({ hasText: 'Last recorded skipped Passes:' });
      await summary.focus();
      await page.keyboard.press('Enter');
      await reason.waitFor({ state: 'visible' });
      assert.match(await notice.locator('#idle-passes li').textContent(), /^2026-01-01 12:00 · Pickup run idle/);
      await notice.locator('#pass-starts summary').click();
      const started = notice.locator('#pass-starts li');
      await started.waitFor({ state: 'visible' });
      assert.equal(await started.locator('time').getAttribute('datetime'), '2026-01-02T15:04:05Z');
      assert.match(await started.textContent(), /^\d{4}-\d{2}-\d{2} \d{2}:\d{2} \S+ · Pickup last fired/);
      assert.equal(await notice.locator('script').count(), 0);
      assert.equal((await notice.textContent()).includes('Needs you'), false);
      for (const [label, section] of [['Ready for review', 'ready-for-review']]) {
        assert.equal(await notice.getByRole('link', { name: label, exact: true }).count(), 0, 'hidden sections must not have dead links');
        assert.ok((await notice.textContent()).includes(`${label} (hidden; show it with Sections or thirdshift console sections --show ${section})`));
      }
      assert.equal(await page.locator('#inbox > .group:visible').count(), 0);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      if (javaScriptEnabled) {
        await page.evaluate(() => { window.visitMarker = 'same idle Inbox'; });
        await replaceRecord(activity, '2026-01-01 12:01:00 Pickup run skipped: Claim limit reached\n');
        const updated = notice.getByText('Pickup run idle on acme/widgets: Claim limit reached', { exact: true });
        await updated.waitFor({ state: 'visible' });
        assert.match(await notice.locator('#idle-passes li').textContent(), /^2026-01-01 12:01 · Pickup run idle/);
        await replaceRecord(fired, '2026-01-03T15:04:05Z');
        await page.waitForFunction(() => document.querySelector('#pass-starts time')?.dateTime === '2026-01-03T15:04:05Z');
        assert.match(await started.textContent(), /^\d{4}-\d{2}-\d{2} \d{2}:\d{2} \S+ · Pickup last fired/);
        assert.equal(await page.evaluate(() => window.visitMarker), 'same idle Inbox');
        await summary.click();
        await updated.waitFor({ state: 'hidden' });
        await replaceRecord(activity, '2026-01-01 12:02:00 Pickup run skipped: no Ready issue on acme/widgets\n');
        await reason.waitFor({ state: 'attached' });
        await reason.waitFor({ state: 'hidden' });
        await summary.click();
        await reason.waitFor({ state: 'visible' });
      }
      assert.deepEqual(errors, []);
      await page.reload();
      await reason.waitFor({ state: 'hidden' });
    }
  } finally {
    await rm(activity, { force: true });
    await rm(fired, { force: true });
    await rm(ready, { force: true });
    await writeFile(config, '[console]\nport = 0\n');
  }
});

test("skipped Passes stay folded during live Commands and preserve toggles across updates", { skip: process.platform !== 'linux' }, async t => {
  const activity = join(home, '.thirdshift/logs/acme/widgets/activity.log');
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  const fixture = JSON.parse(original);
  const stat = await readFile(`/proc/${server.pid}/stat`, 'utf8');
  const start = `${(await readFile('/proc/sys/kernel/random/boot_id', 'utf8')).trim()}:${stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]}`;
  const url = 'https://github.com/acme/widgets/issues/1234567890123456789012345678901234567890';
  const reasons = [
    'Architect run skipped: at the Command limit on acme/widgets: 1 Command is running, pass.command_limit is 1',
    'Fix run skipped: no eligible pull request targeting main on acme/widgets',
    'Pickup run skipped: no Ready issue on acme/widgets',
    'Review run skipped: GitHub Quota wait until 2026-01-01 12:17 EST (core: 499 left)',
    `Triage run skipped: waiting on ${url} <script>unsafe</script> ${'reason'.repeat(60)}`,
  ];
  const recorded = reasons.map(reason => `2026-01-01 12:00:00 ${reason}\n`).join('');
  Object.assign(fixture, { process_id: server.pid, process_start: start, ended_at: null, outcome: null, cause: null, tickets: [] });
  await replaceRecord(path, JSON.stringify(fixture));
  try {
    for (const javaScriptEnabled of [false, true]) {
      for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
        await replaceRecord(activity, recorded);
        const page = await pageFor(t, { javaScriptEnabled, viewport });
        const errors = [];
        page.on('pageerror', error => errors.push(error.message));
        await page.goto(`${origin}/?section=overview`);
        await page.getByText('1 active run', { exact: true }).waitFor();
        assert.equal(await page.getByRole('region', { name: 'No running Commands' }).count(), 0);
        const passes = page.getByRole('complementary', { name: 'Idle Passes' });
        const messages = passes.locator('p');
        await messages.first().waitFor({ state: 'hidden' });
        const summary = passes.locator('summary');
        assert.equal(await summary.count(), 1);
        // A prior row selection must not steal Space/Enter from the disclosure.
        if (javaScriptEnabled) {
          await page.keyboard.press('j');
          await page.locator('.is-selected').first().waitFor();
        }
        await summary.focus();
        await page.keyboard.press('Space');
        await messages.first().waitFor({ state: 'visible' });
        assert.equal(await messages.count(), reasons.length);
        for (const reason of reasons) {
          const expected = reason.replace(' skipped:', ' idle on acme/widgets:');
          await passes.getByText(expected, { exact: true }).waitFor();
        }
        assert.equal(await passes.getByRole('link').getAttribute('href'), url);
        assert.equal(await passes.locator('script').count(), 0);
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        if (javaScriptEnabled) {
          await page.evaluate(() => { window.visitMarker = 'same live Inbox'; });
          await replaceRecord(activity, `${recorded}2026-01-01 12:01:00 Pickup run skipped: updated while open\n`);
          await passes.getByText('Pickup run idle on acme/widgets: updated while open', { exact: true }).waitFor();
          assert.equal(await messages.count(), reasons.length);
        }
        await summary.focus();
        await page.keyboard.press('Enter');
        await messages.first().waitFor({ state: 'hidden' });
        if (javaScriptEnabled) {
          await replaceRecord(activity, `${recorded}2026-01-01 12:02:00 Pickup run skipped: updated while closed\n`);
          const updated = passes.getByText('Pickup run idle on acme/widgets: updated while closed', { exact: true });
          await updated.waitFor({ state: 'attached' });
          await updated.waitFor({ state: 'hidden' });
          await summary.click();
          await updated.waitFor();
          assert.equal(await page.evaluate(() => window.visitMarker), 'same live Inbox');
        } else {
          await summary.click();
          await messages.first().waitFor({ state: 'visible' });
        }
        await page.reload();
        await messages.first().waitFor({ state: 'hidden' });
        assert.deepEqual(errors, []);
        await page.close();
      }
    }
    await rm(activity);
    const page = await pageFor(t);
    await page.goto(`${origin}/?section=overview`);
    await page.getByText('1 active run', { exact: true }).waitFor();
    assert.equal(await page.locator('#idle-passes').count(), 0);
    assert.equal(await page.getByRole('complementary', { name: 'Idle Passes' }).count(), 0);
  } finally {
    await replaceRecord(path, original);
    await rm(activity, { force: true });
  }
});

test("skipped Pass disclosure keeps native keyboard controls after selecting an Inbox row", async t => {
  const activity = join(home, '.thirdshift/logs/acme/widgets/activity.log');
  await writeFile(activity, '2026-01-01 12:00:00 Pickup run skipped: no Ready issue on acme/widgets\n');
  t.after(() => rm(activity, { force: true }));
  const page = await pageFor(t);
  await page.goto(origin);
  await page.keyboard.press('j');
  await page.keyboard.press('j');
  await page.locator('.command.is-selected').waitFor();
  const notice = page.getByRole('region', { name: 'No running Commands' });
  const reason = notice.getByText('Pickup run idle on acme/widgets: no Ready issue on acme/widgets', { exact: true });
  await notice.locator('summary').focus();
  await page.keyboard.press('Space');
  await reason.waitFor({ state: 'visible' });
  await page.keyboard.press('Enter');
  await reason.waitFor({ state: 'hidden' });
  assert.equal(await page.locator('#peek').isVisible(), false);
});

test("explicit Focus light and dark override the system preference", async t => {
  const page = await pageFor(t, { javaScriptEnabled: false });
  const config = join(home, ".thirdshift/config.toml");
  try {
    for (const [theme, system, expected] of [
      ["focus-light", "dark", "rgb(247, 247, 245)"],
      ["focus-dark", "light", "rgb(18, 18, 20)"]
    ]) {
      await writeFile(config, `[console]\nport = 0\ntheme = "${theme}"\n`);
      await page.emulateMedia({ colorScheme: system });
      await page.goto(origin);
      assert.equal(await page.evaluate(() => getComputedStyle(document.body).backgroundColor), expected);
    }
  } finally { await writeFile(config, "[console]\nport = 0\n"); }
});

test("push morphs keep the selected row, folder and scroll without a reload", async t => {
  const page = await pageFor(t, { viewport: { width: 1440, height: 500 } });
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(origin);
  const row = page.locator('.command').filter({ has: page.locator('.subject', { hasText: /^acme\/widgets#1$/ }) });
  await row.click();
  await page.evaluate(() => {
    window.visitMarker = "same document";
    window.selectedRow = document.activeElement;
    window.scrollTo(0, 120);
  });
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const fixture = JSON.parse(await readFile(path, 'utf8'));
  fixture.issue.title = 'Advanced while you watched';
  await replaceRecord(path, JSON.stringify(fixture));
  await row.locator('.issue-title').filter({ hasText: 'Advanced while you watched' }).waitFor();
  assert.equal(await page.evaluate(() => document.activeElement === window.selectedRow && document.activeElement.matches('.command')), true);
  assert.equal(await page.evaluate(() => window.visitMarker), "same document");
  assert.deepEqual(await shownGroups(page), overviewGroups);
  assert.equal(await page.evaluate(() => scrollY), 120);
  assert.deepEqual(errors, []);
});

test("keyboard selection and the open peek survive an Inbox push", async t => {
  const page = await pageFor(t);
  await page.goto(`${origin}/?page=inbox`);
  await page.keyboard.press('j');
  await page.keyboard.press('j');
  const row = page.locator('.is-selected.command');
  const id = await row.getAttribute('id');
  const selector = await row.getAttribute('data-command');
  const path = selector.split('::')[0];
  const original = await readFile(path, 'utf8');
  try {
    await page.keyboard.press('Space');
    await page.locator('#peek dt').first().waitFor();
    const fixture = JSON.parse(original);
    fixture.issue.title = 'Keyboard-selected Command after push';
    await replaceRecord(path, JSON.stringify(fixture));
    await row.locator('.issue-title').filter({ hasText: fixture.issue.title }).waitFor();
    // The folded issue fact previews its title.
    await page.locator('#peek summary').getByText(fixture.issue.title, { exact: true }).waitFor();
    assert.equal(await row.getAttribute('id'), id);
    assert.equal(await row.getAttribute('aria-current'), 'true');
    assert.equal(await page.locator('#peek').isVisible(), true);
    await page.keyboard.press('Space');
    assert.equal(await page.locator('#peek').isVisible(), false);
    await page.keyboard.press('g');
    await page.keyboard.press('w');
    await page.waitForURL('**/?section=working');
    assert.equal(await shownGroup(page).getAttribute('data-group'), 'working');
    await page.locator('#inbox > [data-group="working"] > summary.is-selected').waitFor();
    assert.equal(await page.locator('.is-selected.command').count(), 0);
  } finally { await replaceRecord(path, original); }
});

test("tab title keeps the host while Needs you and favicon follow pushes", async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  const host = await page.locator('header h1').textContent();
  assert.equal(await page.title(), `10 need you · ${host} · thirdshift Console`);
  assert.equal(await page.locator('link[rel="icon"]').getAttribute('href'), '/assets/favicon-urgent.svg');
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const fixtures = [];
  try {
    for (let number = 1; number <= 10; number++) {
      const path = join(dir, `${number}-fixture.command.json`);
      const original = await readFile(path, 'utf8');
      fixtures.push([path, original]);
      const fixture = JSON.parse(original);
      fixture.outcome = 'merged';
      await replaceRecord(path, JSON.stringify(fixture));
    }
    await page.waitForFunction(host => document.title === `0 need you · ${host} · thirdshift Console`, host);
    assert.equal(await page.locator('link[rel="icon"]').getAttribute('href'), '/assets/favicon.svg');
  } finally { for (const [path, original] of fixtures) await replaceRecord(path, original); }
});

test('reader page titles identify the host without JavaScript', async t => {
  const page = await pageFor(t, { javaScriptEnabled: false });
  await page.goto(origin);
  const host = await page.locator('header h1').textContent();
  for (const [path, title] of [
    ['/?page=history', 'History'], ['/?page=security', 'Security'],
    ['/lanes', 'Lanes'], ['/stages', 'Stages'], ['/?page=waterfall', 'Waterfall'],
    ['/logs', 'Logs'], ['/cronjobs', 'Cron jobs'], ['/resources', 'Resources'],
    ['/scores', 'Scores'], ['/bug-origins', 'Bug origins'], ['/experiments', 'Experiments']
  ]) {
    const response = await page.goto(`${origin}${path}`);
    assert.equal(response.status(), 200, path);
    assert.equal(await page.title(), `${title} · ${host} · thirdshift`, path);
  }
  await page.goto(`${origin}/logs`);
  await page.locator('.log-list a').filter({ hasText: 'Command log' }).first().click();
  assert.equal(await page.title(), `Command log · ${host} · thirdshift`);
  await page.goto(origin);
  const command = await page.locator('.command[data-command]').first().getAttribute('data-command');
  const response = await page.goto(`${origin}/stop?${new URLSearchParams({ command })}`);
  assert.equal(response.status(), 200);
  assert.equal(await page.title(), `Stop · ${host} · thirdshift`);
});

test("new since the last visit survives browser storage and clears after looking", async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  await page.waitForFunction(() => localStorage.getItem('thirdshift:console:last-look') !== null);
  await page.goto('about:blank');
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const path = join(dir, '201-fixture.command.json');
  try {
    const fixture = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
    fixture.issue.number = 201;
    fixture.started_at = fixture.ended_at = new Date().toISOString();
    fixture.cause = 'New problem after the last visit';
    await replaceRecord(path, JSON.stringify(fixture));
    await page.goto(origin);
    const row = page.locator('.command').filter({ has: page.locator('.subject', { hasText: /^acme\/widgets#201$/ }) });
    await row.locator('.new').waitFor();
    assert.equal(await page.locator('.new:visible').count(), 1);
    await page.reload();
    assert.equal(await page.locator('.new:visible').count(), 0);
  } finally { await rm(path, { force: true }); }
});

test("cutting the open stream falls back to polling and catches up", async t => {
  const page = await pageFor(t);
  await page.addInitScript(() => {
    const NativeSource = EventSource;
    window.EventSource = class extends NativeSource {
      constructor(...args) { super(...args); window.inboxStream = this; }
    };
  });
  await page.goto(origin);
  await page.waitForFunction(() => window.inboxStream?.readyState === EventSource.OPEN);
  await page.evaluate(() => {
    window.inboxStream.close();
    window.inboxStream.dispatchEvent(new Event('error'));
  });
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  try {
    const fixture = JSON.parse(original);
    fixture.issue.title = 'Caught up by polling';
    await replaceRecord(path, JSON.stringify(fixture));
    await page.getByText('Caught up by polling', { exact: true }).waitFor({ timeout: 12000 });
    assert.equal(await page.evaluate(() => window.inboxStream.readyState), 2);
  } finally { await replaceRecord(path, original); }
});

for (const storage of ['blocked', 'read-only', 'malformed']) {
  test(`live Inbox works with ${storage} browser storage`, async t => {
    const page = await pageFor(t);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(mode => {
      if (mode === 'blocked') Object.defineProperty(window, 'localStorage', { get() { throw new Error('Storage blocked'); } });
      else if (mode === 'read-only') Storage.prototype.setItem = () => { throw new Error('Storage full'); };
      else {
        localStorage.setItem('thirdshift:console:folds', 'false');
        localStorage.setItem('thirdshift:console:folded', '[false]');
        localStorage.setItem('thirdshift:console:last-look', '{broken');
      }
    }, storage);
    await page.goto(origin);
    const needs = page.locator('#inbox > [data-group="needs you"]');
    const count = Number(await needs.locator(':scope > summary .count').textContent());
    await needs.locator(':scope > summary').click();
    await needs.locator(':scope > .commands').waitFor({ state: 'hidden' });
    const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
    const original = await readFile(path, 'utf8');
    try {
      const fixture = JSON.parse(original);
      fixture.issue.title = `Still live with ${storage} storage`;
      await replaceRecord(path, JSON.stringify(fixture));
      await page.getByText(fixture.issue.title, { exact: true }).waitFor({ state: 'attached' });
      assert.equal(await needs.getAttribute('open'), null);
      assert.equal(Number(await needs.locator(':scope > summary .count').textContent()), count);
      assert.deepEqual(await shownGroups(page), overviewGroups);
      await needs.locator(':scope > summary').click();
      await page.getByText(fixture.issue.title, { exact: true }).waitFor();
      assert.deepEqual(errors, []);
    } finally { await replaceRecord(path, original); }
  });
}

{
  test('heartbeat watches Session trace records and is flat when Silent', { skip: process.platform !== 'linux' }, async t => {
    // This fixture borrows the Console's real native process identity. HTTP
    // coverage uses an actual held Run on both Linux and macOS.
    const stat = await readFile(`/proc/${server.pid}/stat`, 'utf8');
    const start = `${(await readFile('/proc/sys/kernel/random/boot_id', 'utf8')).trim()}:${stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]}`;
    const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
    const path = join(dir, '202-fixture.command.json');
    const log = join(dir, '202-fixture.log');
    const session = join(home, 'heartbeat-session.logs.jsonl');
    const event = traceRecord;
    const fixture = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
    Object.assign(fixture, { kind: 'Run', process_id: server.pid, process_start: start, outcome: null, ended_at: null, session_log: session });
    fixture.issue.number = 202;
    const began = new Date(Date.now() - 20 * 60 * 1000).toISOString();
    fixture.stages = [{ name: 'implement', began_at: began, session_log: session }];
    await replaceRecord(path, JSON.stringify(fixture));
    await writeFile(log, 'command');
    await writeFile(session, event('session'));
    try {
      const page = await pageFor(t);
      await page.goto(origin);
      assert.equal(await page.getByRole('region', { name: 'No running Commands' }).count(), 0);
      await folder(page, 'working').click();
      const row = page.locator('.command').filter({ has: page.locator('.subject', { hasText: /^acme\/widgets#202$/ }) });
      const id = await row.getAttribute('id');
      await page.waitForFunction(id => document.getElementById(id).querySelector('.state').getAnimations({ subtree: true }).some(a => a.playState === 'running'), id);
      await page.getByRole('button', { name: 'Pause motion', exact: true }).click();
      assert.equal(await page.evaluate(() => document.getAnimations().length), 0);
      await page.reload();
      assert.equal(await page.getByRole('button', { name: 'Pause motion', exact: true }).getAttribute('aria-pressed'), 'true');
      assert.equal(await page.evaluate(() => document.getAnimations().length), 0);
      await page.getByRole('button', { name: 'Pause motion', exact: true }).click();
      assert.equal(await row.locator('.heartbeat').evaluate(dot => dot.getAnimations().length), 0);
      async function appendTrace(text) {
        // The whole beat can pass between Playwright polls. Capture its state
        // in the browser as soon as the Inbox applies this row's growth.
        const update = await row.evaluateHandle(command => {
          const observed = {};
          const observer = new MutationObserver(() => {
            observer.disconnect();
            const dot = command.querySelector('.heartbeat');
            observed.states = dot.getAnimations().map(animation => animation.playState);
          });
          observer.observe(command, { attributeFilter: ['data-log-growth'] });
          return observed;
        });
        await appendFile(session, event(text));
        const states = await page.waitForFunction(update => update.states, update);
        return states.jsonValue();
      }
      assert.deepEqual(await appendTrace(' growth'), ['running']);
      await page.waitForFunction(id => document.getElementById(id).querySelector('.heartbeat').getAnimations().length === 0, id);
      for (const family of ['garden', 'factory']) {
        await writeFile(join(home, '.thirdshift/config.toml'), `[console]\nport = 0\ntheme = "${family}-auto"\n`);
        await page.waitForFunction(theme => document.documentElement.dataset.theme === theme, `${family}-auto`);
        assert.notEqual(await page.locator('header').evaluate(header => getComputedStyle(header, '::after').animationName), 'none');
        await page.getByRole('button', { name: 'Pause motion', exact: true }).click();
        assert.deepEqual(await appendTrace(' paused growth'), []);
        assert.equal(await page.evaluate(() => document.getAnimations().length), 0);
        await page.getByRole('button', { name: 'Pause motion', exact: true }).click();
        await page.emulateMedia({ reducedMotion: 'reduce' });
        await page.waitForFunction(() => document.getAnimations().length === 0);
        assert.equal(await page.evaluate(() => document.getAnimations().length), 0);
        await page.emulateMedia({ reducedMotion: 'no-preference' });
      }
      const old = new Date(Date.now() - 20 * 60 * 1000);
      await utimes(log, old, old);
      await utimes(session, old, old);
      await page.waitForFunction(id => document.getElementById(id).dataset.state === 'Silent', id);
      assert.equal(await page.getByRole('region', { name: 'No running Commands' }).count(), 0);
      assert.equal(await row.locator('.state').evaluate(state => getComputedStyle(state).animationIterationCount), '3');
      assert.equal(await row.locator('.heartbeat').evaluate(dot => dot.getAnimations().length), 0);
      await page.emulateMedia({ reducedMotion: 'reduce' });
      await page.waitForFunction(() => document.getAnimations().length === 0);
      assert.equal(await page.evaluate(() => document.getAnimations().length), 0);
      await appendFile(log, ' more');
      await page.waitForFunction(id => document.getElementById(id).dataset.logging === 'true', id);
      assert.equal(await row.locator('.heartbeat').evaluate(dot => dot.getAnimations().length), 0);
      fixture.outcome = 'merged'; fixture.ended_at = new Date().toISOString();
      await replaceRecord(path, JSON.stringify(fixture));
      await page.waitForFunction(() => document.documentElement.dataset.live === 'false');
      await page.getByRole('region', { name: 'No running Commands' }).waitFor();
      await page.emulateMedia({ reducedMotion: 'no-preference' });
      assert.equal(await page.evaluate(() => document.getAnimations().length), 0, 'an ended Command must stop the garden and conveyor');
    } finally {
      await Promise.all([path, log, session].map(path => rm(path, { force: true })));
      await writeFile(join(home, '.thirdshift/config.toml'), '[console]\nport = 0\n');
    }
  });
}

test('Ready for review filters and stably sorts through live updates', async t => {
  const logs = join(home, '.thirdshift/logs');
  const dir = join(logs, 'acme/widgets/commands/issue');
  const cache = join(logs, 'github-inbox.json');
  const changed = join(logs, 'github-inbox.changed');
  const previous = await readStartupGitHubAnswer(cache);
  const base = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
  const now = Math.floor(Date.now() / 1000) * 1000;
  const minutesAgo = minutes => new Date(now - minutes * 60_000).toISOString();
  const fixtures = [
    // PR number, CI, mergeability, start and completion (minutes ago).
    [610, 'green', 'mergeable', 19, 1],
    [611, 'red', 'mergeable', 16, 2],
    [612, 'pending', 'unknown', 15, 3],
    [613, 'green', 'conflicting', 17, 4],
    [614, 'no_checks', 'mergeable', 12, 6],
    [615, 'red', 'conflicting', 11, 5],
    [616, undefined, undefined, 7, null],
    [617, 'pending', 'conflicting', 9, 7],
  ];
  const paths = [];
  const subjects = {};
  const pull = number => `https://github.com/acme/widgets/pull/${number}`;
  const publish = async label => {
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects }));
    await writeFile(changed, label);
  };
  const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
  try {
    const writeReady = async (stem, number, start, end) => {
      const path = join(dir, `${stem}-fixture.command.json`);
      paths.push(path);
      await replaceRecord(path, JSON.stringify({ ...base, started_at: minutesAgo(start),
        ended_at: end === null ? null : minutesAgo(end), kind: 'Run',
        issue: null, outcome: 'ready for review', cause: null, tickets: [], pull_request: pull(number) }));
      // Local legacy records estimate their completion from the record's modification time.
      if (end === null) {
        const estimatedEnd = new Date(minutesAgo(8));
        await utimes(path, estimatedEnd, estimatedEnd);
      }
    };
    for (const [number, ci, mergeable, start, end] of fixtures) {
      await writeReady(number, number, start, end);
      if (ci) subjects[pull(number)] = { state: 'Open', ci, mergeable, title: `Review ${number}` };
    }
    // The two Commands overlap, so both still contribute to PR #610.
    await writeReady('610-overlap', 610, 18, 10);
    await publish('Review filter fixture');
    await page.goto(origin);
    const section = page.getByRole('group', { name: 'Ready for review', exact: true });
    const rows = section.locator(':scope > .commands > li > :is(.row-head, .review-heading) > :is(.subject, h4) > a');
    const order = () => rows.evaluateAll(links => links.map(link => Number(link.href.split('/').at(-1))));
    const show = section.getByRole('combobox', { name: 'Show', exact: true });
    const sort = section.getByRole('combobox', { name: 'Sort', exact: true });
    const apply = section.getByRole('button', { name: 'Apply', exact: true });
    const submit = (name, value) => Promise.all([
      page.waitForURL(url => url.searchParams.get(name) === value),
      apply.click(),
    ]);
    const folder = page.getByRole('navigation', { name: 'Inbox sections' }).locator('[data-group="ready for review"]');
    const filters = page.locator('.machine-filter');
    const machine = filters.getByRole('combobox', { name: 'Machine' });
    const localMachine = await machine.locator('option').nth(1).getAttribute('value');
    const scopes = [
      ['machine', 'Machine', localMachine], ['repository', 'Repository', 'acme/widgets'],
    ];
    const selectScope = async (name, label, value) => {
      await filters.getByRole('combobox', { name: label }).selectOption(value);
      await Promise.all([
        page.waitForURL(url => url.searchParams.get(name) === value),
        filters.getByRole('button', { name: 'Filter', exact: true }).click(),
      ]);
    };
    assert.deepEqual(await order(), [610, 611, 612, 613, 615, 614, 617, 616]);
    assert.equal(await show.locator('option:checked').textContent(), 'All pull requests');
    assert.equal(await sort.locator('option:checked').textContent(), 'Most recent first');
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));

    await sort.selectOption({ label: 'CI green first' });
    await submit('ready_sort', 'ci-green-first');
    const greenFirst = [610, 613, 611, 612, 615, 614, 617, 616];
    assert.deepEqual(await order(), greenFirst);
    await folder.click();
    await page.waitForURL(url => url.searchParams.get('section') === 'ready-for-review');
    assert.equal(new URL(page.url()).searchParams.get('ready_sort'), 'ci-green-first');
    await page.reload();
    assert.equal(await sort.inputValue(), 'ci-green-first');
    assert.deepEqual(await order(), greenFirst);
    for (const [name, label, value] of scopes) {
      await selectScope(name, label, value);
      assert.equal(await sort.inputValue(), 'ci-green-first');
      assert.deepEqual(await order(), greenFirst);
    }

    subjects[pull(614)].ci = 'green';
    await publish('PR #614 has green CI');
    await rows.nth(2).filter({ hasText: '#614' }).waitFor();
    assert.deepEqual(await order(), [610, 613, 614, 611, 612, 615, 617, 616]);
    assert.equal(await sort.inputValue(), 'ci-green-first');
    await show.selectOption({ label: 'Hide CI red or Merge conflict' });
    await submit('ready_filter', 'hide-problems');
    assert.deepEqual(await order(), [610, 614, 612, 616]);

    subjects[pull(614)].ci = 'no_checks';
    await publish('Restore the initial CI observations');
    await page.goto(origin);
    assert.deepEqual(await order(), [610, 611, 612, 613, 615, 614, 617, 616]);
    await sort.selectOption({ label: 'CI red or Merge conflict first' });
    await submit('ready_sort', 'problems-first');
    assert.deepEqual(await order(), [611, 613, 615, 617, 610, 612, 614, 616]);

    // Refresh the sorted rows while Show is still being edited.
    await show.selectOption({ label: 'Hide CI red or Merge conflict' });
    subjects[pull(611)].ci = 'green';
    await publish('Red CI recovered');
    await rows.first().filter({ hasText: '#613' }).waitFor();
    assert.deepEqual(await order(), [613, 615, 617, 610, 611, 612, 614, 616]);
    assert.equal(await show.locator('option:checked').textContent(), 'Hide CI red or Merge conflict');
    await submit('ready_filter', 'hide-problems');
    assert.deepEqual(await order(), [610, 611, 612, 614, 616]);

    subjects[pull(611)].ci = 'red';
    await publish('CI failed again');
    await rows.filter({ hasText: '#611' }).waitFor({ state: 'detached' });
    assert.deepEqual(await order(), [610, 612, 614, 616]);
    assert.match(await section.locator(':scope > summary').textContent(), /Ready for review 4/);
    assert.equal(await show.locator('option:checked').textContent(), 'Hide CI red or Merge conflict');
    assert.equal(await sort.locator('option:checked').textContent(), 'CI red or Merge conflict first');
    for (const number of [610, 612, 614, 616]) {
      subjects[pull(number)] = { state: 'Open', ci: 'red', title: `Review ${number}` };
    }
    await publish('All rows now need fixes');
    await section.getByText('All pull requests here have CI red or a Merge conflict.').waitFor();
    assert.deepEqual(await order(), []);
    assert.equal(await page.getByRole('region', { name: 'No running Commands' })
      .getByRole('link', { name: 'Ready for review', exact: true }).count(), 1,
      'the idle notice still points to waiting pull requests when their rows are filtered');
    await show.selectOption({ label: 'All pull requests' });
    await submit('ready_filter', '');
    assert.deepEqual(await order(), [610, 611, 612, 613, 615, 614, 617, 616]);

    await sort.selectOption({ label: 'Oldest first' });
    await submit('ready_sort', 'oldest-first');
    // The legacy Command starts when #617 completed. Keep their existing order for the tie.
    const oldestFirst = [617, 616, 614, 615, 613, 612, 611, 610];
    assert.deepEqual(await order(), oldestFirst);
    const group = section.locator('.review-group');
    assert.equal(await group.locator('.review-heading time').getAttribute('datetime'), minutesAgo(1));
    await group.getByText('2 contributing Commands', { exact: true }).click();
    assert.deepEqual(await group.locator('.review-members .row-head time').evaluateAll(
      times => times.map(time => time.dateTime)), [minutesAgo(1), minutesAgo(10)]);

    await folder.click();
    await page.waitForURL(url => url.searchParams.get('section') === 'ready-for-review');
    assert.equal(new URL(page.url()).searchParams.get('ready_sort'), 'oldest-first');
    await page.reload();
    assert.deepEqual(await order(), oldestFirst);
    assert.equal(await sort.inputValue(), 'oldest-first');

    for (const [name, label, value] of scopes) {
      await selectScope(name, label, value);
      assert.equal(new URL(page.url()).searchParams.get('ready_sort'), 'oldest-first');
      assert.deepEqual(await order(), oldestFirst);
    }

    await show.selectOption({ label: 'Hide CI red or Merge conflict' });
    await submit('ready_filter', 'hide-problems');
    assert.deepEqual(await order(), []);
    for (const number of [616, 612, 610]) subjects[pull(number)].ci = 'green';
    await publish('Three pull requests now have green CI');
    await rows.first().filter({ hasText: '#616' }).waitFor();
    assert.deepEqual(await order(), [616, 612, 610]);
    assert.equal(await show.inputValue(), 'hide-problems');
    assert.equal(await sort.inputValue(), 'oldest-first');
  } finally {
    await page.close();
    for (const path of paths) await rm(path, { force: true });
    await replaceRecord(cache, previous);
    await writeFile(changed, 'Review filter fixture removed');
  }
});

test('Ready rows link PR subjects, show titles and CI across widths, and update live', async t => {
  const logs = join(home, '.thirdshift/logs');
  const dir = join(logs, 'acme/widgets/commands/issue');
  const cache = join(logs, 'github-inbox.json');
  const changed = join(logs, 'github-inbox.changed');
  const previous = await readFile(cache, 'utf8').catch(error => {
    if (error.code !== 'ENOENT') throw error;
    return null;
  });
  const base = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
  const states = [
    [229, 'green', 'CI green', 'ci-green', 'conflicting'], [230, 'red', 'CI red', 'urgent', 'mergeable'],
    [231, 'pending', 'CI pending', 'look', 'unknown'], [232, 'no_checks', 'No CI checks', 'done', 'conflicting'],
    [233, undefined, 'CI unknown', 'done'], [234, null, 'CI unknown', 'done'],
  ];
  const subjects = {};
  const paths = [];
  try {
    for (const [number, ci, , , mergeable] of states) {
      const path = join(dir, `${number}-fixture.command.json`);
      paths.push(path);
      const url = `https://github.com/acme/widgets/pull/${number}`;
      await replaceRecord(path, JSON.stringify({ ...base, kind: number === 232 ? 'Spec run' : 'Run', outcome: 'ready for review',
        cause: null, tickets: number === 232 ? base.tickets : [], pull_request: url,
        issue: number === 229 ? null : { ...base.issue, number, url: `https://github.com/acme/widgets/issues/${number}`, title: 'A distinct issue title that must not replace the PR title' } }));
      // Undefined represents an old cache; null represents an unread PR.
      if (ci !== null) subjects[url] = { state: 'Open', merged_at: null, closed_at: null, ci, mergeable,
        ...(ci === undefined ? {} : { title: `PR ${number}: safely show <script>unsafe()</script> & a long title on phones` }) };
    }
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects }));
    await writeFile(changed, 'CI fixture');
    const rowFor = (page, number) => page.locator(`.command:has(> .row-head > .subject a[href="https://github.com/acme/widgets/pull/${number}"])`);
    const page = await pageFor(t);
    const { APCAcontrast, sRGBtoY } = await import('apca-w3');
    const themes = [
      ['focus-light', 'dark'], ['focus-dark', 'light'],
      ...['focus', 'plain', 'press', 'signal', 'garden', 'factory'].flatMap(family =>
        ['light', 'dark'].map(system => [`${family}-auto`, system])),
    ];
    for (const path of ['/', '/?section=ready-for-review']) {
      await page.goto(`${origin}${path}`);
      const row = rowFor(page, 229);
      const badge = row.locator('.ci').getByText('CI green', { exact: true });
      await badge.waitFor();
      await row.getByText('Merge conflict', { exact: true }).waitFor();
      for (const [theme, system] of themes) {
        await page.emulateMedia({ colorScheme: system });
        await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
        const [{ text, background }] = await badge.evaluate(renderedTextColors);
        const context = `${path} ${theme} on ${system}`;
        if (theme.startsWith('focus-')) {
          const [red, green, blue] = text;
          assert.ok(green > red && green > blue, `${context}: CI green text is rgb(${text.join(', ')})`);
          assert.ok(Math.abs(APCAcontrast(sRGBtoY(text), sRGBtoY(background))) >= 45, `${context}: CI green below APCA Lc 45`);
        }
        assert.ok(contrastRatio(text, background) >= 4.5, `${context}: CI green below AA contrast`);
      }
    }
    for (const javaScriptEnabled of [true, false]) {
      const page = await pageFor(t, { javaScriptEnabled });
      await page.goto(`${origin}/?section=ready-for-review`);
      for (const width of [1440, 1000, 900, 768, 390]) {
        await page.setViewportSize({ width, height: 900 });
        for (const theme of ['focus-light', 'focus-dark', 'signal-light', 'signal-dark']) {
          await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
          for (const [number, ci, label, tag, mergeable] of states) {
            const row = rowFor(page, number);
            assert.equal(await row.getAttribute('data-state'), 'Ready');
            assert.equal(await row.locator('.subject a').textContent(), `acme/widgets#${number}`);
            assert.equal(await row.locator('.row-head > .issue-title').textContent(),
              ci == null ? '(title unavailable)' : `PR ${number}: safely show <script>unsafe()</script> & a long title on phones`);
            assert.equal(await row.locator('script').count(), 0);
            assert.equal(await row.locator('.row-head > .issue-title').isVisible(), true);
            assert.equal(await row.locator('.merge-conflict').count(), mergeable === 'conflicting' ? 1 : 0);
            assert.equal(await row.locator('.command-kind').isVisible(), false, 'the extra label belongs to Done');
            const badges = [[row.locator('.ci'), label, tag]];
            if (mergeable === 'conflicting') badges.push([row.locator('.merge-conflict'), 'Merge conflict', 'urgent']);
            for (const [badge, label, tag] of badges) {
              await badge.getByText(label, { exact: true }).waitFor();
              const seen = await badge.evaluate((node, tag) => {
                const probe = document.createElement('span');
                document.body.append(probe);
                const token = name => { probe.style.color = `var(--${name})`; return getComputedStyle(probe).color; };
                const expected = { color: token(`tag-${tag}-text`), background: token(`tag-${tag}-bg`) };
                probe.remove();
                const style = getComputedStyle(node), rect = node.getBoundingClientRect();
                return { expected, color: style.color, background: style.backgroundColor,
                  clipped: node.scrollWidth > node.clientWidth, fits: rect.left >= 0 && rect.right <= innerWidth };
              }, tag);
              assert.equal(seen.color, seen.expected.color, `${theme}: ${label}`);
              assert.equal(seen.background, seen.expected.background, `${theme}: ${label}`);
              assert.equal(seen.clipped, false, `${width}: ${label} must be readable`);
              assert.equal(seen.fits, true, `${width}: ${label} must fit`);
            }
            const overlap = await row.locator('.row-head').evaluate(head => {
              const checks = head.querySelector('.pr-checks').getBoundingClientRect();
              return [...head.querySelectorAll('.command-kind, .ticket-progress')].some(node => {
                const field = node.getBoundingClientRect();
                return field.left < checks.right && field.right > checks.left &&
                  field.top < checks.bottom && field.bottom > checks.top;
              });
            });
            assert.equal(overlap, false, `${width}: PR checks must not overlap Command kind or Ticket progress`);
          }
        }
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      }
    }
    const row = rowFor(page, 229);
    await row.locator('.merge-conflict').waitFor();
    subjects['https://github.com/acme/widgets/pull/229'].mergeable = 'mergeable';
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects }));
    await writeFile(changed, 'Mergeability changed');
    await row.locator('.merge-conflict').waitFor({ state: 'detached' });
    await row.locator('.ci').getByText('CI green', { exact: true }).waitFor();
    subjects['https://github.com/acme/widgets/pull/229'].ci = 'red';
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects }));
    await writeFile(changed, 'CI changed');
    await row.locator('.ci').getByText('CI red', { exact: true }).waitFor();
    assert.equal(await row.getAttribute('data-state'), 'Ready');
    subjects['https://github.com/acme/widgets/pull/229'].title = 'Renamed PR <title> & ship';
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects }));
    await writeFile(changed, 'Title changed');
    await row.locator('.issue-title').getByText('Renamed PR <title> & ship', { exact: true }).waitFor();
    // Both pointer and native keyboard activation open the GitHub tab.
    const url = 'https://github.com/acme/widgets/pull/229';
    let peeks = 0;
    page.on('request', request => { if (new URL(request.url()).pathname === '/peek') peeks++; });
    for (const activation of ['pointer', 'keyboard']) {
      await page.goto(`${origin}/?section=ready-for-review`);
      const link = rowFor(page, 229).locator('.subject a');
      await assertGitHubOpensNewTab(page, link, url, activation === 'keyboard');
      assert.equal(peeks, 0, `${activation} PR activation must not open Details`);
    }
  } finally {
    for (const path of paths) await rm(path, { force: true });
    if (previous === null) await rm(cache, { force: true });
    else await replaceRecord(cache, previous);
    await writeFile(changed, 'CI fixture removed');
  }
});

test('Landing, Ready and Stopping rows carry their state, Theme tags and still-able motion', { skip: process.platform !== 'linux' }, async t => {
  // The live fixtures borrow the Console's own process identity, as above.
  const stat = await readFile(`/proc/${server.pid}/stat`, 'utf8');
  const start = `${(await readFile('/proc/sys/kernel/random/boot_id', 'utf8')).trim()}:${stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]}`;
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const base = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
  const now = new Date().toISOString();
  const live = stage => ({ kind: 'Run', process_id: server.pid, process_start: start, ended_at: null, outcome: null, cause: null, stages: [{ name: stage, began_at: now, session_log: null }] });
  const fixtures = {
    211: live('CI watch'),
    212: { ended_at: now, outcome: 'ready for review', cause: null, pull_request: 'https://github.com/acme/widgets/pull/212' },
    213: live('implement'),
  };
  const subjectUrl = number => number === 212
    ? 'https://github.com/acme/widgets/pull/212' : `https://github.com/acme/widgets/issues/${number}`;
  const stop = join(dir, '213-fixture.command.stop.json');
  const paths = [stop];
  for (const [number, change] of Object.entries(fixtures)) {
    const path = join(dir, `${number}-fixture.command.json`);
    paths.push(path, join(dir, `${number}-fixture.log`));
    await replaceRecord(path, JSON.stringify({ ...base, ...change, issue: { ...base.issue, number: Number(number), url: `https://github.com/acme/widgets/issues/${number}` } }));
    await writeFile(join(dir, `${number}-fixture.log`), 'command\n');
  }
  try {
    const page = await pageFor(t);
    await page.goto(origin);
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await folder(page, 'done').click();
      await folder(page, 'overview').click();
      assert.deepEqual(await shownGroups(page), overviewGroups);
      for (const [group, title, number] of [
        ['needs you', 'Needs you', 1], ['ready for review', 'Ready for review', 212],
        ['landing', 'Landing', 211], ['working', 'Working', 213]
      ]) {
        const section = page.getByRole('group', { name: title, exact: true });
        assert.equal(await section.getByRole('heading', { name: new RegExp(`^${title} \\d+$`) }).isVisible(), true);
        assert.equal(await section.locator(`.subject a[href="${subjectUrl(number)}"]`).isVisible(), true, group);
      }
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    }
    for (const group of ['ready for review', 'landing', 'working']) await folder(page, group).click();
    const row = number => page.locator(`[data-group] > .commands > .command:has(> .row-head > .subject a[href="${subjectUrl(number)}"])`);
    const look = (number, tag) => row(number).evaluate((node, tag) => {
      const probe = document.createElement('span');
      document.body.append(probe);
      const token = name => { probe.style.color = `var(--${name})`; return getComputedStyle(probe).color; };
      const want = { text: token(`tag-${tag}-text`), bg: token(`tag-${tag}-bg`), done: token('tag-done-bg') };
      probe.remove();
      const label = node.querySelector(':scope > .row-head > .state');
      const style = getComputedStyle(label);
      return { ...want, state: node.dataset.state, word: label.textContent, color: style.color, background: style.backgroundColor, marker: getComputedStyle(label, '::before').content, spin: getComputedStyle(label, '::before').animationName };
    }, tag);
    for (const theme of ['focus-light', 'signal-light']) {
      await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
      for (const [number, state, tag, group] of [[211, 'Landing', 'landing', 'landing'], [212, 'Ready', 'ready', 'ready for review']]) {
        assert.equal(await row(number).evaluate(node => node.closest('[data-group]').dataset.group), group);
        const seen = await look(number, tag);
        assert.equal(seen.state, state, `${theme}: ${number}`);
        assert.equal(seen.word, state, `${theme}: ${number}`);
        assert.equal(seen.color, seen.text, `${theme}: ${state} tag text`);
        assert.equal(seen.background, seen.bg, `${theme}: ${state} tag background`);
        if (theme === 'signal-light') assert.notEqual(seen.background, seen.done, `${theme}: ${state} must not fall back to Done`);
      }
      const landing = await look(211, 'landing');
      assert.notEqual(landing.marker, 'none', 'Landing keeps the live-activity marker');
      assert.equal(landing.spin, 'working');
      const working = await look(213, 'working');
      assert.deepEqual([working.state, working.word, working.background, working.spin], ['live', 'live', working.bg, 'working']);
    }
    // A Stop request reaches the open Inbox through its live update.
    await replaceRecord(stop, JSON.stringify({ who: 'fixture', requeue: false }));
    await page.waitForFunction(() => document.querySelector('.command:has(> .row-head > .subject a[href$="/issues/213"])')?.dataset.state === 'Stopping');
    assert.equal(await row(213).evaluate(node => node.closest('[data-group]').dataset.group), 'working');
    const stripe = () => row(213).evaluate(node => ({ word: node.querySelector(':scope > .row-head > .state').textContent, height: getComputedStyle(node, '::after').height, motion: getComputedStyle(node, '::after').animationName, running: node.getAnimations({ subtree: true }).length }));
    assert.deepEqual(await stripe(), { word: 'Stopping', height: '3px', motion: 'activity-drift', running: 1 });
    await page.getByRole('button', { name: 'Pause motion', exact: true }).click();
    assert.deepEqual(await stripe(), { word: 'Stopping', height: '3px', motion: 'none', running: 0 });
    assert.equal(await page.evaluate(() => document.getAnimations().length), 0);
    await page.getByRole('button', { name: 'Pause motion', exact: true }).click();
    await page.emulateMedia({ reducedMotion: 'reduce' });
    assert.deepEqual(await stripe(), { word: 'Stopping', height: '3px', motion: 'none', running: 0 });
    // Needs you rows keep their kind beside the new states.
    assert.equal(await row(1).getAttribute('data-state'), 'Failed');
  } finally {
    await Promise.all(paths.map(path => rm(path, { force: true })));
  }
});

test("a push keeps a Pass row selected, with its dispatch in Details rather than the list", async t => {
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/security');
  await mkdir(dir, { recursive: true });
  const path = join(dir, '20261019T110000+0000~security.command.json');
  const now = new Date().toISOString();
  const fixture = {
    version: 1, kind: 'Security run', name: 'secure-fixture', repository: 'acme/widgets', hostname: 'fixture',
    issue: null, process_id: 0, process_start: 'gone', harness: 'codex', model: null, effort: null,
    started_at: now, ended_at: now, stages: [], session_log: null, outcome: 'failed', cause: 'Pass failure', issue_branch: null, pull_request: null
  };
  fixture.dispatched = [{ ...fixture, kind: 'Run', name: 'issue-303', issue: { number: 303, url: 'https://github.com/acme/widgets/issues/303', title: 'Dispatch before push' } }];
  await replaceRecord(path, JSON.stringify(fixture));
  try {
    const page = await pageFor(t);
    await page.goto(origin);
    const child = page.locator('.command').filter({ has: page.locator(':scope > .row-head > .subject', { hasText: /^acme\/widgets#303$/ }) });
    const pass = page.locator('#inbox > .group > .commands > .command').filter({ has: child });
    assert.equal(await child.isVisible(), false);
    await pass.locator(':scope > .row-head > .state').click();
    const id = await pass.getAttribute('id');
    fixture.dispatched[0].issue.title = 'Dispatch after push';
    await replaceRecord(path, JSON.stringify(fixture));
    await child.locator('.issue-title').filter({ hasText: 'Dispatch after push' }).waitFor({ state: 'attached' });
    assert.equal(await page.evaluate(() => document.activeElement.id), id);
    const ids = await page.locator('.command').evaluateAll(rows => rows.map(row => row.id));
    assert.equal(new Set(ids).size, ids.length);
  } finally { await rm(path, { force: true }); }
});

test("selection survives a move into the Done folder and regains focus when it is opened", async t => {
  const path = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(path, 'utf8');
  try {
    const page = await pageFor(t);
    await page.goto(origin);
    const row = page.locator('.command').filter({ has: page.locator(':scope > .row-head > .subject', { hasText: /^acme\/widgets#1$/ }) });
    await row.click();
    const id = await row.getAttribute('id');
    const fixture = JSON.parse(original);
    fixture.outcome = 'merged';
    await replaceRecord(path, JSON.stringify(fixture));
    await page.waitForFunction(id => document.getElementById(id)?.closest('.group').dataset.group === 'done', id);
    assert.equal(await page.evaluate(() => document.querySelector('.command[aria-current="true"]')?.id ?? document.activeElement.id), id);
    assert.deepEqual(await shownGroups(page), overviewGroups);
    await folder(page, 'done').click();
    await page.waitForFunction(id => document.activeElement.id === id, id);
  } finally { await replaceRecord(path, original); }
});

test("a push during a record replacement keeps the selected row selected and focused", async t => {
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const path = join(dir, '2-fixture.command.json');
  const otherLog = join(dir, '3-fixture.log');
  const [original, originalLog] = await Promise.all([readFile(path, 'utf8'), readFile(otherLog, 'utf8')]);
  try {
    const page = await pageFor(t);
    await page.goto(origin);
    const rowFor = number => page.locator('.command').filter({ has: page.locator(':scope > .row-head > .subject', { hasText: new RegExp(`^acme/widgets#${number}$`) }) });
    const row = rowFor(2);
    await row.click();
    const id = await row.getAttribute('id');
    const other = await rowFor(3).getAttribute('id');
    // Each morph restores selection before its mutations are delivered here.
    await page.evaluate(id => {
      window.unselected = [];
      new MutationObserver(() => {
        const node = document.getElementById(id);
        if (node?.getAttribute('aria-current') !== 'true' || document.activeElement !== node) {
          window.unselected.push(node ? `${document.activeElement.tagName} focused` : 'row missing');
        }
      }).observe(document.getElementById('inbox'), { subtree: true, childList: true, characterData: true, attributes: true });
    }, id);
    const fixture = JSON.parse(original);
    const title = fixture.issue.title;
    fixture.issue.title = 'Replaced while a push arrived';
    let pushedMidway = false;
    await replaceRecord(path, JSON.stringify(fixture), {
      // Another row's log growth pushes the page while the record is replaced.
      async midway() {
        const growth = await page.locator(`[id="${other}"]`).getAttribute('data-log-growth');
        await appendFile(otherLog, 'Growth during a replacement\n');
        await page.waitForFunction(([other, growth]) => document.getElementById(other).dataset.logGrowth !== growth, [other, growth]);
        // That push still read the whole earlier record.
        assert.deepEqual(await page.evaluate(() => window.unselected), []);
        assert.equal(await row.locator('.issue-title').textContent(), title);
        pushedMidway = true;
      }
    });
    assert.equal(pushedMidway, true);
    await row.locator('.issue-title').filter({ hasText: fixture.issue.title }).waitFor();
    assert.deepEqual(await page.evaluate(() => window.unselected), []);
    assert.equal(await page.evaluate(() => document.activeElement.id), id);
  } finally {
    await replaceRecord(path, original);
    await writeFile(otherLog, originalLog);
  }
});

test("folders switch in place and Back and Forward return to them, including a URL that names none", async t => {
  const page = await pageFor(t, { viewport: { width: 1440, height: 900 } });
  await page.goto(`${origin}/?page=inbox`);
  await page.evaluate(() => { window.sameDocument = true; });
  await page.waitForURL('**/?section=overview');
  await folder(page, 'done').click();
  await page.waitForURL('**/?section=done');
  assert.equal(await shownGroup(page).getAttribute('data-group'), 'done');
  await page.goBack();
  await page.waitForURL('**/?section=overview');
  assert.deepEqual(await shownGroups(page), overviewGroups);
  await page.goForward();
  await page.waitForURL('**/?section=done');
  assert.equal(await shownGroup(page).getAttribute('data-group'), 'done');
  assert.equal(await page.evaluate(() => window.sameDocument), true, 'switching folders never reloads');
  // An entry that names no folder gets the server's default.
  await page.evaluate(() => history.pushState(null, '', '/'));
  await folder(page, 'resolved').click();
  await page.goBack();
  // The reload names the default folder in the URL as soon as it loads.
  await page.waitForURL('**/?section=overview');
  assert.deepEqual(await shownGroups(page), overviewGroups);
});

test("hiding the open folder with Sections returns to Overview", async t => {
  const config = join(home, '.thirdshift/config.toml');
  const directory = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const merged = join(directory, '225-fixture.command.json');
  const fixture = JSON.parse(await readFile(join(directory, '1-fixture.command.json'), 'utf8'));
  fixture.issue = { number: 225, url: 'https://github.com/acme/widgets/issues/225', title: 'Merged fixture' };
  fixture.outcome = 'merged';
  await replaceRecord(merged, JSON.stringify(fixture));
  const page = await pageFor(t, { viewport: { width: 1440, height: 900 } });
  try {
    await page.goto(`${origin}/?section=needs-you`);
    assert.equal(await folder(page, 'ready for review').getAttribute('data-empty'), '');
    await page.getByRole('button', { name: 'Sections', exact: true }).click();
    await page.getByLabel('Show Needs you', { exact: true }).uncheck();
    await page.getByRole('button', { name: 'Save sections' }).click();
    await page.locator('#inbox .folders a[data-group="needs you"][hidden]').waitFor({ state: 'attached' });
    await page.waitForURL('**/?section=overview');
    assert.deepEqual(await shownGroups(page), ['ready for review', 'landing', 'working', 'done', 'resolved']);
  } finally {
    await writeFile(config, '[console]\nport = 0\n');
    await rm(merged, { force: true });
  }
});

test("every keyboard action preserves list nodes and Escape closes one layer at a time", async t => {
  const page = await pageFor(t, { viewport: { width: 1440, height: 900 } });
  await page.goto(origin);
  await page.evaluate(() => {
    window.rowsBefore = [...document.querySelectorAll('.command')];
    window.listChanges = [];
    for (const list of document.querySelectorAll('.commands')) {
      new MutationObserver(records => window.listChanges.push(...records.map(r => r.type)))
        .observe(list, { childList: true, subtree: true });
    }
  });
  const selected = page.locator('.is-selected');
  const detailsShow = () => page.waitForFunction(() => document.querySelector('#peek-content [name="command"]')?.value === document.querySelector('.is-selected')?.dataset.command);
  // Nothing is selected or open on load; Space opens Details, which then follows j and k.
  assert.equal(await selected.count(), 0);
  assert.equal(await page.locator('#peek').isVisible(), false);
  await page.keyboard.press('j');
  await page.locator('#inbox > [data-group="needs you"] > summary.is-selected').waitFor();
  await page.keyboard.press('j');
  const first = await selected.getAttribute('id');
  await page.keyboard.press('Space');
  await detailsShow();
  await page.keyboard.press('j');
  assert.notEqual(await selected.getAttribute('id'), first);
  await detailsShow();
  await page.keyboard.press('k');
  assert.equal(await selected.getAttribute('id'), first);
  await page.keyboard.press('k');
  assert.equal(await selected.evaluate(el => el.matches('summary')), true, 'k returns to the heading');
  await page.keyboard.press('k');
  assert.equal(await selected.evaluate(el => el.parentElement.dataset.group), 'resolved', 'k wraps to the last visible heading, folded Resolved');
  await page.keyboard.press('j');
  await page.keyboard.press('j');
  assert.equal(await selected.getAttribute('id'), first);
  await page.keyboard.press('Space');
  assert.equal(await page.locator('#peek').isVisible(), false);
  await page.keyboard.press('Space');
  await page.locator('#peek dt').first().waitFor();
  const peekBox = await page.locator('#peek').boundingBox();
  const mainBox = await page.locator('main').boundingBox();
  assert.ok(peekBox.x >= mainBox.x + mainBox.width, 'peek is beside the list');
  await page.keyboard.press('?');
  assert.equal(await page.locator('#keys').evaluate(el => el.open), true);
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('#keys').evaluate(el => el.open), false);
  assert.equal(await page.locator('#peek').isVisible(), true);
  await page.keyboard.press('g');
  assert.equal(await page.locator('#jumps').isVisible(), true);
  assert.match(await page.locator('#jumps').textContent(), /History/);
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('#jumps').isVisible(), false);
  assert.equal(await page.locator('#peek').isVisible(), true);
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('#peek').isVisible(), false);
  assert.equal(await selected.count(), 1);
  await page.keyboard.press('Escape');
  assert.equal(await selected.count(), 0);
  for (const [letter, group, slug] of [['r', 'ready for review', 'ready-for-review'], ['l', 'landing', 'landing'], ['w', 'working', 'working'], ['d', 'done', 'done'], ['v', 'resolved', 'resolved'], ['n', 'needs you', 'needs-you']]) {
    await page.keyboard.press('g');
    await page.keyboard.press(letter);
    await page.waitForURL(`**/?section=${slug}`);
    assert.equal(await shownGroup(page).getAttribute('data-group'), group);
    assert.equal(await folder(page, group).getAttribute('aria-current'), 'page');
  }
  assert.equal(await selected.getAttribute('id'), first, 'opening a folder selects its first row');
  await page.keyboard.press('g');
  await page.keyboard.press('u');
  await page.waitForURL('**/?section=overview');
  assert.deepEqual(await shownGroups(page), overviewGroups);
  assert.deepEqual(await page.evaluate(() => window.listChanges), []);
  assert.equal(await page.evaluate(() => window.rowsBefore.every((row, i) => row === document.querySelectorAll('.command')[i])), true);
  await page.keyboard.press('Enter');
  await page.waitForURL('**/log?*');
  assert.match(await page.locator('body').textContent(), /Full Command output/);
});

test("page keys, jump letters and URLs survive reload and the peek is a phone bottom sheet", async t => {
  const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
  await page.goto(origin);
  for (const [key, name] of [['2', 'lanes'], ['3', 'stages'], ['4', 'waterfall'], ['5', 'history'], ['6', 'logs'], ['7', 'security'], ['1', 'inbox']]) {
    await page.keyboard.press(key);
    await page.waitForURL(`**/?page=${name}`);
    await page.reload();
    assert.equal(await page.locator('main h1, main h2').first().textContent(), name[0].toUpperCase() + name.slice(1));
    assert.equal(await page.locator('#peek').isVisible(), false);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  }
  for (const [letter, name] of [['b', 'lanes'], ['t', 'stages'], ['f', 'waterfall'], ['h', 'history'], ['o', 'logs'], ['s', 'security'], ['i', 'inbox']]) {
    await page.keyboard.press('g');
    await page.keyboard.press(letter);
    await page.waitForURL(`**/?page=${name}`);
  }
  for (const [letter, path] of [['a', '/account'], ['c', '/console-log']]) {
    await page.keyboard.press('g');
    await page.keyboard.press(letter);
    await page.waitForURL(`${origin}${path}`);
    await page.goto(`${origin}/?page=inbox`);
  }
  await page.keyboard.press('j');
  await page.keyboard.press('j');
  await page.keyboard.press('Space');
  await page.locator('#peek dt').first().waitFor();
  const box = await page.locator('#peek').boundingBox();
  assert.ok(box.y > 0 && Math.abs(box.y + box.height - 844) < 2);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.reload();
  assert.equal(await page.locator('#peek').isVisible(), false);
});

test('History filters and Security findings and sessions work from a phone', async t => {
  const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
  const streams = [];
  const errors = [];
  page.on('request', request => { if (new URL(request.url()).pathname === '/events') streams.push(request.url()); });
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${origin}/?page=history`);
  assert.match(await page.title(), /^History ·/);
  assert.equal(await page.locator('.command').count(), 11);
  await page.locator('select[name=outcome]').selectOption('failed');
  await page.locator('select[name=outcome]').focus();
  await page.keyboard.press('7');
  assert.equal(new URL(page.url()).searchParams.get('page'), 'history', 'select keeps normal keys');
  await page.locator('select[name=repository]').selectOption('acme/widgets');
  await page.getByRole('button', { name: 'Filter', exact: true }).click();
  await page.waitForURL('**/\?page=history&outcome=failed&repository=*');
  assert.equal(await page.locator('.command').count(), 10);
  await page.goto(`${origin}/?page=security`);
  assert.equal(await page.locator('.command').count(), 1);
  assert.match(await page.locator('[aria-label="Security findings"]').textContent(), /Bound <input> before storage.*high/);
  assert.equal(await page.locator('.command input').count(), 0);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.locator('.command .state').first().click();
  await page.locator('#peek dt').first().waitFor();
  assert.match(await page.locator('#peek').textContent(), /Bound <input> before storage/);
  assert.match(await page.title(), /^Security ·/);
  assert.deepEqual(streams, []);
  assert.deepEqual(errors, []);
  await page.locator('#peek .peek-traces > summary').click();
  await page.locator('#peek a').filter({ hasText: 'Session trace:' }).click();
  await page.waitForURL('**/log?*');
  assert.match(await page.locator('body').textContent(), /Security Session output/);
});

test("Enter activates the focused Security session link", async t => {
  const page = await pageFor(t, { viewport: { width: 1440, height: 900 } });
  await page.goto(`${origin}/?page=security`);
  await page.locator('.command .state').first().click();
  await page.locator('#peek .peek-traces > summary').click();
  const sessionLink = page.locator('#peek a').filter({ hasText: 'Session trace:' });
  await sessionLink.waitFor();
  await sessionLink.focus();
  await page.keyboard.press('Enter');
  await page.waitForURL('**/log?*');
  assert.ok(new URL(page.url()).searchParams.has('session'),
    `focused Session link opened the Command log instead: ${page.url()}`);
  assert.match(await page.locator('body').textContent(), /Security Session output/);
});

test('Enter and Space activate focused peek buttons', async t => {
  const page = await pageFor(t);
  await page.goto(`${origin}/?page=security`);
  for (const key of ['Enter', 'Space']) {
    await page.locator('.command .state').first().click();
    await page.locator('#peek dt').first().waitFor();
    await page.locator('[data-close-peek]').focus();
    await page.keyboard.press(key);
    assert.equal(await page.locator('#peek').isVisible(), false);
    assert.equal(new URL(page.url()).searchParams.get('page'), 'security');
  }
});

test('a Ready for review heading copies every contributing Command with the fold closed', async t => {
  const logs = join(home, '.thirdshift/logs');
  const directory = join(logs, 'acme/widgets/commands/issue');
  const cache = join(logs, 'github-inbox.json');
  const previous = await readStartupGitHubAnswer(cache);
  const fixture = JSON.parse(await readFile(join(directory, '1-fixture.command.json'), 'utf8'));
  const paths = ['2460-copy', '2460-overlap-copy'].map(name => join(directory, `${name}.command.json`));
  const minutesAgo = minutes => new Date(Date.now() - minutes * 60_000).toISOString();
  const pr = 'https://github.com/acme/widgets/pull/12';
  const subjects = { [pr]: { state: 'Open', ci: 'red', mergeable: 'conflicting', title: 'Group copied with its contributors' } };
  const keepAnswer = async () => {
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects }));
    await writeFile(join(logs, 'github-inbox.changed'), subjects[pr].title);
  };
  try {
    for (const [index, path] of paths.entries()) {
      await replaceRecord(path, JSON.stringify({ ...fixture, kind: 'Run', issue: null,
        outcome: 'ready for review', cause: `Contribution ${index + 1}`, pull_request: pr,
        started_at: minutesAgo(20 - index), ended_at: minutesAgo(1 + index),
      }));
    }
    await keepAnswer();
    const page = await pageFor(t);
    await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
    await freezeCopyClock(page);
    const group = page.locator('.review-group').filter({ has: page.getByRole('heading', { name: 'acme/widgets#12' }) });
    const heading = group.locator('.review-heading');
    const fold = group.locator(':scope > details');
    const copy = heading.getByRole('button', { name: 'Copy', exact: true });
    const status = heading.locator('[data-copy-status]');
    const clipboard = () => page.evaluate(() => navigator.clipboard.readText());
    let copied;
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(viewport);
      for (const section of ['overview', 'ready-for-review']) {
        await page.goto(`${origin}/?section=${section}`);
        await heading.getByText(subjects[pr].title, { exact: true }).waitFor();
        assert.equal(await copy.isVisible(), true, `PR heading has Copy in ${section} at ${viewport.width}px`);
        const box = await copy.boundingBox();
        assert.ok(box.x >= 0 && box.x + box.width <= viewport.width);
        assert.equal(await fold.getAttribute('open'), null);
        const requests = [];
        const recordRequest = request => requests.push(request.url());
        page.on('request', recordRequest);
        if (section === 'overview') await copy.click();
        else await copy.press('Enter');
        await status.filter({ hasText: /^Copied\.$/ }).waitFor();
        page.off('request', recordRequest);
        copied = await clipboard();
        assert.match(copied, /^thirdshift · Ready for review\n/);
        for (const fact of [`acme/widgets#12 (${pr})`, subjects[pr].title, 'CI red', 'Merge conflict']) {
          assert.ok(copied.split('\n\n')[0].includes(fact), fact);
        }
        assert.equal(copied.match(/^thirdshift show /gm).length, 2);
        assert.equal(await fold.getAttribute('open'), null);
        assert.equal(await page.locator('#peek').isVisible(), false);
        assert.deepEqual(requests.filter(url => /\/(peek|logs?)(\?|\/|$)|github\.com/.test(url)), []);
        assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      }
    }

    await fold.locator('summary').click();
    const members = await fold.locator('.review-members > .command').all();
    for (const member of members) {
      await member.getByRole('button', { name: 'Copy', exact: true }).click();
      await member.locator('[data-copy-status]').filter({ hasText: /^Copied\.$/ }).waitFor();
      const facts = (await clipboard()).replace(/^thirdshift · Ready for review\n/, '');
      assert.ok(copied.includes(facts), 'group includes the same facts as member Copy');
    }
    await fold.locator('summary').click();

    subjects[pr].title = 'Updated group title';
    await keepAnswer();
    await heading.getByText(subjects[pr].title, { exact: true }).waitFor();
    assert.equal(await status.textContent(), 'Copied.');
    assert.equal(await fold.getAttribute('open'), null);
    // The same PR can briefly render as a single Command during a live update.
    const departing = await readFile(paths[1], 'utf8');
    await rm(paths[1]);
    await page.locator('.command[id="ready-pr-acme/widgets/12"]').waitFor();
    await replaceRecord(paths[1], departing);
    await copy.waitFor();
    assert.equal(await status.textContent(), 'Copied.');
    await page.clock.fastForward(3500);
    assert.equal(await status.textContent(), '');

    await page.evaluate(() => Object.defineProperty(navigator, 'clipboard', { value: undefined }));
    await copy.press('Space');
    const dialog = page.getByRole('dialog', { name: 'Inbox information' });
    await dialog.waitFor();
    const field = dialog.getByRole('textbox', { name: 'Information to share with an agent' });
    const snapshot = await field.inputValue();
    assert.ok(snapshot.includes(subjects[pr].title));
    assert.equal(snapshot.match(/^thirdshift show /gm).length, 2);
    assert.equal(await field.evaluate(field => field.value.slice(field.selectionStart, field.selectionEnd)), snapshot);
    await dialog.getByRole('button', { name: 'Close', exact: true }).click();
    assert.equal(await fold.getAttribute('open'), null);
    assert.equal(await page.locator('#peek').isVisible(), false);
  } finally {
    await Promise.all(paths.map(path => rm(path, { force: true })));
    await replaceRecord(cache, previous);
    await writeFile(join(logs, 'github-inbox.changed'), 'Restored kept GitHub answer');
  }
});

test('a Ready for review Command keeps its copy confirmation when its PR stops being grouped', async t => {
  const logs = join(home, '.thirdshift/logs');
  const directory = join(logs, 'acme/widgets/commands/issue');
  const cache = join(logs, 'github-inbox.json');
  const previous = await readStartupGitHubAnswer(cache);
  const fixture = JSON.parse(await readFile(join(directory, '1-fixture.command.json'), 'utf8'));
  const primary = join(directory, '610-fixture.command.json');
  const overlap = join(directory, '610-overlap-fixture.command.json');
  const now = Date.now();
  const minutesAgo = minutes => new Date(now - minutes * 60_000).toISOString();
  const pull = 'https://github.com/acme/widgets/pull/610';
  const ready = { ...fixture, kind: 'Run', issue: null, outcome: 'ready for review',
    cause: null, tickets: [], pull_request: pull };
  const other = { ...ready, started_at: minutesAgo(18), ended_at: minutesAgo(10) };
  try {
    await replaceRecord(primary, JSON.stringify({ ...ready, started_at: minutesAgo(19), ended_at: minutesAgo(1) }));
    await replaceRecord(overlap, JSON.stringify(other));
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects: {
      [pull]: { state: 'Open', ci: 'green', mergeable: 'mergeable', title: 'Review 610' },
    } }));
    await writeFile(join(logs, 'github-inbox.changed'), 'Review grouping fixture');
    const page = await pageFor(t);
    await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
    await freezeCopyClock(page);
    await page.goto(`${origin}/?section=ready-for-review`);
    const section = page.locator('#inbox > [data-group="ready for review"]');
    const row = section.locator('.command[data-command*="610-fixture.command.json"]');
    const status = row.locator('.copy [role="status"]');
    await section.getByText('2 contributing Commands', { exact: true }).click();
    await row.getByRole('button', { name: 'Copy', exact: true }).click();
    await status.filter({ hasText: /^Copied\.$/ }).waitFor();

    await page.clock.fastForward(1000);
    await replaceRecord(overlap, JSON.stringify({ ...other, outcome: 'failed', cause: 'Updated Command outcome' }));
    const remaining = section.locator(':scope > .commands > .command[data-command*="610-fixture.command.json"]');
    await remaining.getByRole('button', { name: 'Copy', exact: true }).waitFor();
    assert.equal(await status.textContent(), 'Copied.');
    await page.clock.fastForward(2500);
    assert.equal(await status.textContent(), '');
  } finally {
    await Promise.all([rm(primary, { force: true }), rm(overlap, { force: true })]);
    await replaceRecord(cache, previous);
    await writeFile(join(logs, 'github-inbox.changed'), 'Restored kept GitHub answer');
  }
});

test('Ready for review copies rendered context in Overview and its folder without changing Details', async t => {
  const logs = join(home, '.thirdshift/logs');
  const dir = join(logs, 'acme/widgets/commands/issue');
  const path = join(dir, '2174-copy.command.json');
  const log = join(dir, '2174-copy.log');
  const cache = join(logs, 'github-inbox.json');
  const previous = await readStartupGitHubAnswer(cache);
  const fixture = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
  const pr = 'https://github.com/acme/widgets/pull/2174';
  const subjects = { [pr]: { state: 'Open', ci: 'red', mergeable: 'conflicting', title: 'Copy ready PR context' } };
  Object.assign(fixture, { kind: 'Run', outcome: 'ready for review', cause: null, pull_request: pr });
  try {
    await replaceRecord(path, JSON.stringify(fixture));
    await writeFile(log, 'Output must not be copied or fetched\n');
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects }));
    await writeFile(join(logs, 'github-inbox.changed'), 'copy ready context');
    const page = await pageFor(t);
    await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(viewport);
      for (const section of ['overview', 'ready-for-review']) {
        await page.goto(`${origin}/?section=${section}`);
        const row = page.locator('[data-group="ready for review"] > .commands > .command');
        await row.getByText('Copy ready PR context', { exact: true }).waitFor({ state: 'attached' });
        await row.locator('.ci').getByText('CI red', { exact: true }).waitFor({ state: 'attached' });
        const selector = await row.getAttribute('data-command');
        const copy = row.getByRole('button', { name: 'Copy', exact: true });
        assert.equal(await copy.isVisible(), true);
        const box = await copy.boundingBox();
        assert.ok(box.x >= 0 && box.x + box.width <= viewport.width);
        const url = page.url();
        const requests = [];
        const recordRequest = request => requests.push(request.url());
        page.on('request', recordRequest);
        await copy.click();
        await row.locator('[data-copy-status]').filter({ hasText: 'Copied.' }).waitFor();
        page.off('request', recordRequest);
        const text = await page.evaluate(() => navigator.clipboard.readText());
        assert.match(text, /^thirdshift · Ready for review\n/);
        assert.ok(text.includes(`Machine: ${await row.getAttribute('data-machine')}`));
        assert.ok(text.includes(`Command: ${selector}`));
        for (const fact of ['acme/widgets', 'Copy ready PR context', pr, 'Ready for review', 'CI red', 'Merge conflict', 'Ticket #98']) assert.ok(text.includes(fact), fact);
        for (const link of ['.peek-link', '.row-actions a[href^="/log"]']) {
          assert.ok(text.includes(new URL(await row.locator(link).getAttribute('href'), origin).href));
        }
        assert.ok(text.includes(`thirdshift show '${selector}' --json`));
        assert.doesNotMatch(text, /Output must not be copied or fetched|Dismiss|Copy fix command/);
        assert.equal(await page.locator('#peek').isVisible(), false);
        assert.equal(page.url(), url);
        assert.deepEqual(requests.filter(url => /\/(peek|log|logs)(\?|\/)/.test(url)), []);
        // Native keyboard activation must preserve an already open Details pane too.
        await row.locator(':scope > .row-head > .state').click();
        await page.locator('#peek dt').first().waitFor();
        const details = await page.locator('#peek-content').textContent();
        for (const key of ['Enter', 'Space']) {
          await page.evaluate(() => navigator.clipboard.writeText('Waiting for keyboard copy'));
          await copy.focus();
          await page.keyboard.press(key);
          await page.waitForFunction(() => navigator.clipboard.readText().then(text => text.startsWith('thirdshift · Ready for review\n')));
          assert.ok((await page.evaluate(() => navigator.clipboard.readText())).includes(pr));
          assert.equal(await page.locator('#peek-content').textContent(), details);
          assert.equal(page.url(), url);
        }
        await page.locator('[data-close-peek]').click();
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      }
    }
    subjects[pr].title = 'Updated ready title';
    await replaceRecord(cache, JSON.stringify({ version: 1, subjects }));
    await writeFile(join(logs, 'github-inbox.changed'), 'updated copy context');
    const row = page.locator('[data-group="ready for review"] > .commands > .command');
    await row.getByText('Updated ready title', { exact: true }).waitFor({ state: 'attached' });
    assert.equal(await row.locator('.copy [data-copy-status]').textContent(), 'Copied.');
    await row.getByRole('button', { name: 'Copy', exact: true }).click();
    await page.waitForFunction(() => navigator.clipboard.readText().then(text => text.includes('Updated ready title')));
  } finally {
    await Promise.all([path, log].map(path => rm(path, { force: true })));
    await replaceRecord(cache, previous);
    await writeFile(join(logs, 'github-inbox.changed'), 'restore copy context');
  }
});

test('Inbox Copy is available in Working, Landing, Done and Resolved folders', { skip: process.platform !== 'linux' }, async t => {
  const stat = await readFile(`/proc/${server.pid}/stat`, 'utf8');
  const start = `${(await readFile('/proc/sys/kernel/random/boot_id', 'utf8')).trim()}:${stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]}`;
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const base = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
  const fixtures = [
    ['working', 'Working', { process_id: server.pid, process_start: start, ended_at: null, outcome: null, stages: [{ name: 'implement', began_at: new Date().toISOString() }] }],
    ['landing', 'Landing', { process_id: server.pid, process_start: start, ended_at: null, outcome: null, stages: [{ name: 'CI watch', began_at: new Date().toISOString() }] }],
    ['done', 'Done', { outcome: 'merged' }],
    ['resolved', 'Resolved', { outcome: 'merged', started_at: new Date(Date.now() - 172800000).toISOString(), ended_at: new Date(Date.now() - 172800000).toISOString() }],
  ];
  const paths = [];
  try {
    for (const [index, [, , change]] of fixtures.entries()) {
      const path = join(dir, `2180-${index}.command.json`);
      paths.push(path);
      await replaceRecord(path, JSON.stringify({ ...base, kind: 'Run', cause: null, tickets: [], ...change,
        issue: { number: 2180 + index, url: `https://github.com/acme/widgets/issues/${2180 + index}`, title: 'Copy another Inbox section' } }));
    }
    const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
    await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
    for (const [index, [section, title]] of fixtures.entries()) {
      await page.goto(`${origin}/?section=${section}`);
      const row = page.locator(`.command[data-command$="2180-${index}.command.json"]`);
      const copy = row.getByRole('button', { name: 'Copy', exact: true });
      await copy.click();
      await row.locator('[data-copy-status]').filter({ hasText: 'Copied.' }).waitFor();
      const text = await page.evaluate(() => navigator.clipboard.readText());
      assert.ok(text.startsWith(`thirdshift · ${title}\n`));
      assert.ok(text.includes(`https://github.com/acme/widgets/issues/${2180 + index}`));
      assert.equal(await page.locator('#peek').isVisible(), false);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    }
  } finally { await Promise.all(paths.map(path => rm(path, { force: true }))); }
});

for (const clipboard of ['refused', 'unavailable']) {
  test(`Ready for review keeps the fallback snapshot through live updates with clipboard ${clipboard}`, async t => {
    const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
    const path = join(dir, '2175-copy.command.json');
    const fixture = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
    Object.assign(fixture, { kind: 'Run', outcome: 'ready for review', cause: null, tickets: [], pull_request: 'https://github.com/acme/widgets/pull/2175' });
    try {
      await replaceRecord(path, JSON.stringify(fixture));
      const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
      await page.addInitScript(clipboard => {
        if (clipboard === 'unavailable') Object.defineProperty(navigator, 'clipboard', { value: undefined });
        else navigator.clipboard.writeText = () => Promise.reject(new DOMException('refused', 'NotAllowedError'));
      }, clipboard);
      await page.goto(`${origin}/?section=ready-for-review`);
      const row = page.locator('.command[data-command$="2175-copy.command.json"]');
      await row.getByRole('button', { name: 'Copy', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'Inbox information' });
      const field = dialog.getByRole('textbox', { name: 'Information to share with an agent' });
      await dialog.waitFor();
      const text = await field.inputValue();
      assert.match(text, /^thirdshift · Ready for review\n/);
      assert.ok(text.includes('https://github.com/acme/widgets/pull/2175'));
      assert.equal(await field.evaluate(field => field.value.slice(field.selectionStart, field.selectionEnd)), text);
      fixture.harness = 'claude';
      await replaceRecord(path, JSON.stringify(fixture));
      await row.getByText('claude · gpt-6 · high', { exact: true }).waitFor({ state: 'attached' });
      assert.equal(await field.inputValue(), text);
      assert.equal(await field.evaluate(field => field.value.slice(field.selectionStart, field.selectionEnd)), text);
      assert.equal(await field.evaluate(field => document.activeElement === field), true);
      await dialog.getByRole('button', { name: 'Close', exact: true }).click();
      assert.equal(await page.locator('#peek').isVisible(), false);
      assert.equal(new URL(page.url()).searchParams.get('section'), 'ready-for-review');
    } finally { await rm(path, { force: true }); }
  });
}

test('Needs you copies problem context and links for an agent by keyboard', async t => {
  const directory = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const recordPath = join(directory, '1365-copy.command.json');
  const logPath = join(directory, '1365-copy.log');
  const fixture = JSON.parse(await readFile(join(directory, '1-fixture.command.json'), 'utf8'));
  fixture.issue = { number: 1365, url: 'https://github.com/acme/widgets/issues/1365', title: "Copy <script>alert('unsafe')</script> as text" };
  fixture.cause = 'Copy fixture failure';
  fixture.started_at = fixture.ended_at = new Date().toISOString();
  await replaceRecord(recordPath, JSON.stringify(fixture));
  await writeFile(logPath, 'Copy fixture output\n');
  t.after(async () => { await rm(recordPath, { force: true }); await rm(logPath, { force: true }); });
  const page = await pageFor(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  await freezeCopyClock(page);
  await page.goto(origin);
  const row = page.locator('[data-group="needs you"] > .commands > .command').filter({
    has: page.locator('.subject', { hasText: /^acme\/widgets#1365$/ })
  });
  const selector = await row.getAttribute('data-command');
  const copy = row.getByRole('button', { name: 'Copy', exact: true });
  // The one-line row offers Copy without opening Command details.
  assert.equal(await copy.isVisible(), true);
  await copy.focus({ timeout: 3000 });
  await page.keyboard.press('Enter');
  const status = row.locator('.copy [role="status"]');
  await status.filter({ hasText: /^Copied\.$/ }).waitFor();
  const text = await page.evaluate(() => navigator.clipboard.readText());
  assert.match(text, /Needs you/);
  assert.ok(text.includes(`Machine: ${await page.locator('header h1').textContent()}`));
  assert.ok(text.includes('acme/widgets#1365'));
  assert.ok(text.includes("Copy <script>alert('unsafe')</script> as text"));
  assert.ok(text.includes('Failed'));
  assert.ok(text.includes('Copy fixture failure'));
  assert.ok(text.includes('codex · gpt-6 · high'));
  assert.ok(text.includes('https://github.com/acme/widgets/issues/1365'));
  assert.ok(text.includes('Ticket #98 · waiting on #97'));
  assert.ok(text.includes(`${origin}/peek?`));
  assert.ok(text.includes(`${origin}/log?`));
  assert.ok(text.includes(`${origin}/logs/command/`));
  assert.ok(text.includes(`thirdshift show '${selector}' --json`));
  assert.doesNotMatch(text, /Dismiss|New since you last looked|csrf|Copy CLI/);
  assert.equal(await page.locator('#peek').isVisible(), false);
  assert.equal(await page.locator('[data-group="resolved"] .subject', { hasText: /^acme\/widgets#1365$/ }).count(), 0);
  await page.clock.fastForward(2000);
  fixture.cause = 'Updated after copying';
  await replaceRecord(recordPath, JSON.stringify(fixture));
  await row.getByText(fixture.cause, { exact: true }).waitFor({ state: 'attached' });
  assert.equal(await status.textContent(), 'Copied.');
  await copy.focus();
  await page.keyboard.press('Enter');
  assert.match(await page.evaluate(() => navigator.clipboard.readText()), /Updated after copying/);
  await page.clock.fastForward(1500);
  assert.equal(await status.textContent(), 'Copied.', 'The first copy must not clear the second confirmation');
  await page.clock.fastForward(2000);
  assert.equal(await status.textContent(), '');
  await page.goto(`${origin}/?page=history`);
  assert.equal(await page.getByRole('button', { name: 'Copy', exact: true }).count(), 0);
});

for (const clipboard of ['refused', 'unavailable']) {
  test(`Needs you keeps selected context through live updates when clipboard is ${clipboard}`, async t => {
    const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
    await page.addInitScript(clipboard => {
      if (clipboard === 'unavailable') Object.defineProperty(navigator, 'clipboard', { value: undefined });
      else navigator.clipboard.writeText = () => Promise.reject(new DOMException('refused', 'NotAllowedError'));
    }, clipboard);
    await page.goto(origin);
    const row = page.locator('[data-group="needs you"] > .commands > .command').filter({
      has: page.locator('.subject', { hasText: /^acme\/widgets#1$/ })
    });
    const recordPath = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
    const original = await readFile(recordPath, 'utf8');
    await row.getByRole('button', { name: 'Copy', exact: true }).focus();
    await page.keyboard.press('Space');
    const dialog = page.getByRole('dialog', { name: 'Inbox information' });
    await dialog.waitFor();
    const field = dialog.getByRole('textbox', { name: 'Information to share with an agent' });
    const text = await field.inputValue();
    assert.ok(text.includes('distinct fixture failure 1'));
    assert.ok(text.includes('https://github.com/acme/widgets/issues/1'));
    assert.ok(text.includes('thirdshift show'));
    assert.equal(await field.evaluate(field => field.value.slice(field.selectionStart, field.selectionEnd)), text);
    assert.equal(await field.evaluate(field => document.activeElement === field), true);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    try {
      const updated = JSON.parse(original);
      updated.cause = 'Updated while the copy dialog is open';
      await replaceRecord(recordPath, JSON.stringify(updated));
      await row.getByText(updated.cause, { exact: true }).waitFor({ state: 'attached' });
      assert.equal(await field.inputValue(), text);
      assert.equal(await field.evaluate(field => field.value.slice(field.selectionStart, field.selectionEnd)), text);
      await dialog.getByRole('button', { name: 'Close', exact: true }).focus();
      await page.keyboard.press('5');
      assert.equal(new URL(page.url()).searchParams.get('page'), null);
      await page.keyboard.press('Enter');
      await dialog.waitFor({ state: 'hidden' });
      assert.equal(await page.locator('#peek').isVisible(), false);
    } finally { await replaceRecord(recordPath, original); }
  });
}

test('Command details copies its show command to the clipboard', async t => {
  const page = await pageFor(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  await page.goto(`${origin}/?page=security`);
  const selector = await page.locator('.command').first().getAttribute('data-command');
  await page.locator('.command .state').first().click();
  await page.locator('#peek dt').first().waitFor();
  const expected = `thirdshift show '${selector}' --json`;
  assert.equal(await page.locator('#peek code').filter({ hasText: 'thirdshift show' }).textContent(), expected);
  // The CLI line stays one line, cut off, with Copy CLI at its end.
  const line = page.locator('#peek .peek-cli').filter({ hasText: 'thirdshift show' });
  const [code, button] = [await line.locator('code').boundingBox(), await line.getByRole('button', { name: 'Copy CLI' }).boundingBox()];
  assert.ok(code.height < 2 * 18 && Math.abs(code.y + code.height / 2 - (button.y + button.height / 2)) < 8, JSON.stringify({ code, button }));
  assert.ok(button.x > code.x + code.width);
  await page.locator('#peek').getByRole('button', { name: 'Copy CLI', exact: true }).click();
  await page.locator('#peek').getByRole('status').filter({ hasText: 'CLI copied.' }).waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), expected);
});

test('Command details open folded, keep opened facts through a push and copy a path from its icon', async t => {
  const page = await pageFor(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  await page.goto(origin);
  const row = page.locator('[data-group="needs you"] > .commands > .command').filter({
    has: page.locator('.subject', { hasText: /^acme\/widgets#1$/ })
  });
  await showDetails(page, row);
  const issue = page.locator('#peek details[data-fact="issue"]');
  await issue.waitFor();
  assert.equal(await page.locator('#peek details[data-fact][open]').count(), 0);
  await issue.locator('> summary').click();
  const recordPath = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(recordPath, 'utf8');
  const updated = JSON.parse(original);
  const originalCause = updated.cause;
  const details = page.locator('#peek-content');
  const file = page.locator('#peek dd.file').first();
  let path;
  try {
    updated.cause = 'Pushed while a fact is open';
    await replaceRecord(recordPath, JSON.stringify(updated));
    await details.getByText(updated.cause, { exact: true }).waitFor();
    assert.equal(await page.locator('#peek details[data-fact="issue"]').getAttribute('open'), '');

    path = await file.locator('.tail').getAttribute('title');
    const box = await file.boundingBox();
    assert.ok(box.height < 2 * 18, JSON.stringify(box));
    // Exercise a pane refresh while the clipboard write is pending.
    await page.exposeFunction('waitForRestoredDetails', () =>
      details.getByText(originalCause, { exact: true }).waitFor());
    await page.evaluate(async () => {
      const writeText = navigator.clipboard.writeText.bind(navigator.clipboard);
      await writeText('');
      navigator.clipboard.writeText = async text => {
        await window.waitForRestoredDetails();
        await writeText(text);
      };
    });
    await file.locator('.copy-icon').click();
  } finally { await replaceRecord(recordPath, original); }
  // The copy finishes after the restoring push replaced its icon, and ticks the fresh one.
  await file.locator('.copy-icon[data-copied]').waitFor();
  await page.waitForFunction(async expected => (await navigator.clipboard.readText()) === expected, path);
});

test('a path copy icon keeps its tick when a push replaces Command details', async t => {
  const page = await pageFor(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  // Hold each clipboard write until the test releases it, so a push lands mid-copy.
  await page.addInitScript(() => {
    const write = navigator.clipboard.writeText.bind(navigator.clipboard);
    navigator.clipboard.writeText = text => new Promise(resolve => { window.releaseCopy = () => resolve(write(text)); });
  });
  await page.goto(origin);
  const row = page.locator('[data-group="needs you"] > .commands > .command').filter({
    has: page.locator('.subject', { hasText: /^acme\/widgets#1$/ })
  });
  await showDetails(page, row);
  const file = page.locator('#peek dd.file').first();
  const path = await file.locator('.tail').getAttribute('title');
  const clicked = await file.locator('.copy-icon').elementHandle();
  await file.locator('.copy-icon').click();
  await page.waitForFunction(() => typeof window.releaseCopy === 'function');
  const recordPath = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(recordPath, 'utf8');
  try {
    const updated = JSON.parse(original);
    updated.cause = 'Pushed while a path is copying';
    await replaceRecord(recordPath, JSON.stringify(updated));
    await page.locator('#peek-content').getByText(updated.cause, { exact: true }).waitFor();
    assert.equal(await clicked.evaluate(icon => icon.isConnected), false, 'The push must replace the clicked icon');
    await page.evaluate(() => window.releaseCopy());
    await file.locator('.copy-icon[data-copied]').waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), path);
    // A later push keeps the tick it already shows.
    updated.cause = 'Pushed again after the copy';
    await replaceRecord(recordPath, JSON.stringify(updated));
    await page.locator('#peek-content').getByText(updated.cause, { exact: true }).waitFor();
    assert.equal(await file.locator('.copy-icon[data-copied]').getAttribute('aria-label'), 'Copied');
  } finally { await replaceRecord(recordPath, original); }
});

test('a path copy ticks each icon for that path through a push, and only in its own Command', async t => {
  const page = await pageFor(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  // Hold each clipboard write until the test releases it and the copy handler has finished.
  await page.addInitScript(() => {
    const write = navigator.clipboard.writeText.bind(navigator.clipboard);
    navigator.clipboard.writeText = text => new Promise(resolve => {
      window.releaseCopy = async () => {
        window.releaseCopy = null;
        const done = write(text);
        resolve(done);
        await done;
        await new Promise(settled => setTimeout(settled));
      };
    });
  });
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const paths = [1, 2].map(number => join(dir, `${number}-fixture.command.json`));
  const originals = await Promise.all(paths.map(path => readFile(path, 'utf8')));
  // A Command records its session log for itself and again for its stage; another Command shares it.
  const shared = join(home, 'shared-session.logs.jsonl');
  const withLog = (text, cause) => JSON.stringify({
    ...JSON.parse(text), cause, session_log: shared,
    stages: [{ name: 'implement', began_at: new Date().toISOString(), session_log: shared }]
  });
  const row = number => page.locator('[data-group="needs you"] > .commands > .command').filter({
    has: page.locator('.subject', { hasText: new RegExp(`^acme/widgets#${number}$`) })
  });
  const sharedIcons = page.locator(`#peek .copy-icon[data-copy-text="${shared}"]`);
  const copied = page.locator('#peek .copy-icon[data-copied]');
  const copyShared = async () => {
    await page.locator('#peek details[data-fact]').evaluateAll(folds => folds.forEach(fold => { fold.open = true; }));
    await sharedIcons.first().click();
    await page.waitForFunction(() => typeof window.releaseCopy === 'function');
  };
  try {
    await replaceRecord(paths[0], withLog(originals[0], 'Shares a session log'));
    await replaceRecord(paths[1], withLog(originals[1], 'Shares the same session log'));
    await page.goto(origin);
    await showDetails(page, row(1));
    await page.locator('#peek-content').getByText('Shares a session log', { exact: true }).waitFor();
    const shown = await sharedIcons.count();
    assert.ok(shown >= 2, `${shown} icons copy the shared path`);
    await copyShared();
    await page.evaluate(() => window.releaseCopy());
    assert.equal(await copied.count(), shown);
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), shared);
    await replaceRecord(paths[0], withLog(originals[0], 'Pushed after copying a shared path'));
    await page.locator('#peek-content').getByText('Pushed after copying a shared path', { exact: true }).waitFor();
    assert.equal(await copied.count(), shown);
    // A copy that finishes after another Command's details open leaves that Command's icons alone.
    await copyShared();
    await showDetails(page, row(2));
    await page.locator('#peek-content').getByText('Shares the same session log', { exact: true }).waitFor();
    await page.evaluate(() => window.releaseCopy());
    assert.ok(await sharedIcons.count() > 0);
    assert.equal(await copied.count(), 0);
  } finally { await Promise.all(paths.map((path, index) => replaceRecord(path, originals[index]))); }
});

test('a refused path copy selects the path in the pane a push left', async t => {
  const page = await pageFor(t);
  await page.addInitScript(() => {
    navigator.clipboard.writeText = () => new Promise((_, reject) => { window.refuseCopy = () => reject(new Error('refused')); });
  });
  await page.goto(origin);
  const row = page.locator('[data-group="needs you"] > .commands > .command').filter({
    has: page.locator('.subject', { hasText: /^acme\/widgets#1$/ })
  });
  await showDetails(page, row);
  const file = page.locator('#peek dd.file').first();
  const path = await file.locator('.tail').getAttribute('title');
  await file.locator('.copy-icon').click();
  await page.waitForFunction(() => typeof window.refuseCopy === 'function');
  const recordPath = join(home, '.thirdshift/logs/acme/widgets/commands/issue/1-fixture.command.json');
  const original = await readFile(recordPath, 'utf8');
  try {
    const updated = JSON.parse(original);
    updated.cause = 'Pushed while a refused copy is pending';
    await replaceRecord(recordPath, JSON.stringify(updated));
    await page.locator('#peek-content').getByText(updated.cause, { exact: true }).waitFor();
    await page.evaluate(() => window.refuseCopy());
    await page.waitForFunction(text => getSelection().toString() === text, path);
  } finally { await replaceRecord(recordPath, original); }
});

test('Command details selects its show command when the clipboard is refused', async t => {
  const page = await pageFor(t);
  await page.addInitScript(() => {
    navigator.clipboard.writeText = () => Promise.reject(new DOMException('refused', 'NotAllowedError'));
  });
  await page.goto(`${origin}/?page=security`);
  const selector = await page.locator('.command').first().getAttribute('data-command');
  await page.locator('.command .state').first().click();
  await page.locator('#peek dt').first().waitFor();
  await page.locator('#peek').getByRole('button', { name: 'Copy CLI', exact: true }).click();
  await page.locator('#peek').getByRole('status').filter({ hasText: 'Selected; copy it with your keyboard.' }).waitFor();
  assert.equal(await page.evaluate(() => getSelection().toString()), `thirdshift show '${selector}' --json`);
});

test('Command details keeps its fallback selection across a live refresh', { skip: process.platform !== 'linux' }, async t => {
  const stat = await readFile(`/proc/${server.pid}/stat`, 'utf8');
  const start = `${(await readFile('/proc/sys/kernel/random/boot_id', 'utf8')).trim()}:${stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]}`;
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const path = join(dir, '203-fixture.command.json');
  const session = join(home, 'copy-session.logs.jsonl');
  const fixture = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
  Object.assign(fixture, { kind: 'Run', process_id: server.pid, process_start: start, outcome: null, ended_at: null, session_log: session });
  fixture.issue.number = 203;
  fixture.stages = [{ name: 'implement', began_at: new Date().toISOString(), session_log: session }];
  await replaceRecord(path, JSON.stringify(fixture));
  await writeFile(join(dir, '203-fixture.log'), 'command');
  await writeFile(session, traceRecord('session'));
  try {
    const page = await pageFor(t);
    await page.addInitScript(() => {
      navigator.clipboard.writeText = () => Promise.reject(new DOMException('refused', 'NotAllowedError'));
    });
    await page.goto(origin);
    await folder(page, 'working').click();
    const row = page.locator('.command').filter({ has: page.locator('.subject', { hasText: /^acme\/widgets#203$/ }) });
    await row.locator('.state').click();
    await page.locator('#peek [data-live="true"]').waitFor();
    const line = page.locator('#peek .peek-cli').filter({ hasText: 'thirdshift show' });
    await line.getByRole('button', { name: 'Copy CLI', exact: true }).click();
    await page.locator('#peek').getByRole('status').filter({ hasText: 'Selected; copy it with your keyboard.' }).waitFor();
    const cli = await page.evaluate(() => getSelection().toString());
    assert.match(cli, /^thirdshift show '.*' --json$/);
    const before = await line.elementHandle();
    await appendFile(session, traceRecord(' growth'));
    await appendFile(join(dir, '203-fixture.log'), ' more');
    await page.waitForFunction(old => !old.isConnected, before, { timeout: 5000 });
    assert.equal(await page.evaluate(() => getSelection().toString()), cli);
  } finally { await rm(path, { force: true }); }
});

test('Logs rows open the shared reader and page keys work from the reader', async t => {
  const page = await pageFor(t);
  await page.goto(`${origin}/?page=logs`);
  // One repository's logs show open under its name; j/k step through both.
  assert.equal(await page.locator('.log-group[open]').count(), 1);
  await page.keyboard.press('j');
  assert.equal(await page.locator('.log-group > summary.is-selected').count(), 1);
  await page.keyboard.press('j');
  assert.equal(await page.locator('.is-selected.log-row').count(), 1);
  await page.keyboard.press('z');
  assert.equal(await page.locator('.log-group > summary.is-selected').count(), 1);
  await page.keyboard.press('Enter');
  await page.waitForURL(/\/logs\/[a-f0-9]+$/);
  await page.keyboard.press('5');
  await page.waitForURL('**/?page=history');
  await page.keyboard.press('g');
  await page.keyboard.press('o');
  await page.waitForURL('**/?page=logs');
});

test('the active-run total follows live trees, stays visible and fits every Theme on a phone', { skip: process.platform !== 'linux' }, async t => {
  // The live fixtures borrow the Console's own process identity, as above.
  const stat = await readFile(`/proc/${server.pid}/stat`, 'utf8');
  const start = `${(await readFile('/proc/sys/kernel/random/boot_id', 'utf8')).trim()}:${stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]}`;
  const dir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  const config = join(home, '.thirdshift/config.toml');
  const base = JSON.parse(await readFile(join(dir, '1-fixture.command.json'), 'utf8'));
  const now = new Date().toISOString();
  const live = { kind: 'Run', process_id: server.pid, process_start: start, ended_at: null, outcome: null, cause: null, tickets: [], stages: [{ name: 'implement', began_at: now, session_log: null }] };
  const issue = number => ({ ...base.issue, number, url: `https://github.com/acme/widgets/issues/${number}` });
  const spec = join(dir, '221-fixture.command.json');
  const tickets = [222, 223].map(number => join(dir, `221-fixture.command.issue-${number}.child.json`));
  const separate = join(dir, '224-fixture.command.json');
  const write = (path, number, change = {}) => replaceRecord(path, JSON.stringify({ ...base, ...live, issue: issue(number), ...change }));
  const ended = { outcome: 'merged', ended_at: now };
  try {
    const page = await pageFor(t, { viewport: { width: 390, height: 844 } });
    await page.goto(origin);
    const total = page.locator('#inbox > .active-runs');
    assert.equal(await total.locator('strong').textContent(), '0 active runs');
    await write(spec, 221, { kind: 'Spec run' });
    for (const [index, path] of tickets.entries()) await write(path, 222 + index, { parent_record: spec });
    await page.waitForFunction(() => document.querySelector('#inbox > .active-runs strong').textContent === '1 active run');
    assert.equal(await page.getByRole('region', { name: 'No running Commands' }).count(), 0);
    await write(separate, 224);
    await page.waitForFunction(() => document.querySelector('#inbox > .active-runs strong').textContent === '2 active runs');
    await page.locator('#inbox > [data-group="working"] > summary').click();
    await page.locator('#inbox > [data-group="working"] > .commands').waitFor({ state: 'hidden' });
    assert.equal(await total.locator('strong').textContent(), '2 active runs');
    // Moving between folders, into and out of the live work, leaves the total alone.
    for (const group of ['working', 'needs you']) {
      await folder(page, group).click();
      assert.equal(await shownGroup(page).getAttribute('data-group'), group);
      assert.equal(await total.locator('strong').textContent(), '2 active runs');
    }
    // A Spec's Ticket ending while the Spec continues keeps its one run.
    await write(tickets[0], 222, { parent_record: spec, ...ended });
    await page.waitForTimeout(1500);
    assert.equal(await total.locator('strong').textContent(), '2 active runs');
    // Hidden sections and every built-in Theme keep the total readable on a phone.
    await writeFile(config, '[console]\nport = 0\nhidden_sections = ["needs-you", "ready-for-review", "landing", "working", "done", "resolved"]\n');
    await page.waitForFunction(() => document.querySelectorAll('#inbox > details.group:not([hidden])').length === 0);
    for (const family of ['focus', 'plain', 'press', 'signal', 'garden', 'factory']) {
      for (const mode of ['light', 'dark']) {
        await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, `${family}-${mode}`);
        assert.equal(await total.isVisible(), true, `${family}-${mode}`);
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${family}-${mode}`);
      }
    }
    await write(separate, 224, ended);
    await page.waitForFunction(() => document.querySelector('#inbox > .active-runs strong').textContent === '1 active run');
    await write(tickets[1], 223, { parent_record: spec, ...ended });
    await write(spec, 221, { kind: 'Spec run', ...ended });
    await page.waitForFunction(() => document.querySelector('#inbox > .active-runs strong').textContent === '0 active runs');
    await page.getByRole('region', { name: 'No running Commands' }).waitFor();
  } finally {
    await Promise.all([spec, separate, ...tickets].map(path => rm(path, { force: true })));
    await writeFile(config, '[console]\nport = 0\n');
  }
});

test('Release run Done and Needs you headers link the bump PR and published Release across Themes and viewports', async t => {
  const releaseDir = join(home, '.thirdshift/logs/acme/widgets/commands/release');
  const issueDir = join(home, '.thirdshift/logs/acme/widgets/commands/issue');
  await mkdir(releaseDir, { recursive: true });
  const base = JSON.parse(await readFile(join(issueDir, '1-fixture.command.json'), 'utf8'));
  const now = new Date().toISOString();
  const donePath = join(releaseDir, 'release-done.command.json');
  const needsPath = join(releaseDir, 'release-needs-you.command.json');
  const unlinkedPath = join(releaseDir, 'release-unlinked.command.json');
  const releaseRecord = (name, changes) => JSON.stringify({
    ...base,
    kind: 'Release run',
    name,
    issue: null,
    tickets: [],
    started_at: now,
    ended_at: now,
    stages: [],
    session_log: null,
    ...changes,
  });
  try {
    await replaceRecord(donePath, releaseRecord('release-20261115T080000', {
      outcome: 'merged',
      cause: null,
      pull_request: 'https://github.com/acme/widgets/pull/18',
      release_url: 'https://github.com/acme/widgets/releases/tag/v0.2.0',
    }));
    await replaceRecord(needsPath, releaseRecord('release-20261115T070000', {
      outcome: 'failed',
      cause: 'bump PR review blocked',
      pull_request: 'https://github.com/acme/widgets/pull/17',
      release_url: 'https://github.com/acme/widgets/releases/tag/v0.1.9',
    }));
    await replaceRecord(unlinkedPath, releaseRecord('release-20261115T060000', {
      outcome: 'merged',
      cause: null,
      pull_request: 'https://github.com/acme/widgets/pull/16',
    }));

    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      for (const javaScriptEnabled of [true, false]) {
        const page = await pageFor(t, { viewport, javaScriptEnabled });
        if (javaScriptEnabled) {
          await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
        }
        await page.goto(`${origin}/?section=done`);
        const doneHead = page.locator('#inbox .command[data-command*="release-done.command.json"] > .row-head');
        const unlinkedHead = page.locator('#inbox .command[data-command*="release-unlinked.command.json"] > .row-head');
        const ticketHead = page.locator('#inbox .command[data-command*="1-fixture.command.json"] > .row-head');

        assert.equal(
          await doneHead.locator('.subject > a').getAttribute('href'),
          'https://github.com/acme/widgets/pull/18'
        );
        assert.equal(await doneHead.locator('.subject > a').textContent(), 'acme/widgets#18');
        const doneRelease = doneHead.locator('.subject .release-target > a');
        assert.equal(await doneRelease.textContent(), 'Release v0.2.0');
        assert.equal(
          await doneRelease.getAttribute('href'),
          'https://github.com/acme/widgets/releases/tag/v0.2.0'
        );
        assert.equal(await unlinkedHead.locator('.release-target').count(), 0);
        assert.equal(await ticketHead.locator('.release-target').count(), 0);

        for (const family of ['focus', 'plain', 'press', 'signal', 'garden', 'factory']) {
          for (const mode of ['light', 'dark']) {
            const theme = `${family}-${mode}`;
            await page.evaluate(name => { document.documentElement.dataset.theme = name; }, theme);
            await page.evaluate(() => document.fonts.ready);
            for (const selector of ['.subject > a', '.release-target > a', '.command-kind', '.state', '.gist', '.age']) {
              const layout = await doneHead.locator(selector).evaluate(node => {
                const box = node.getBoundingClientRect();
                const range = document.createRange();
                range.selectNodeContents(node);
                const rects = [...range.getClientRects()];
                return {
                  box: box.toJSON(),
                  rects: rects.map(rect => rect.toJSON()),
                  visible: box.width > 0 && box.height > 0 && rects.length > 0 && rects.every(rect =>
                    rect.left >= box.left - 1 && rect.right <= box.right + 1 &&
                    rect.left >= 0 && rect.right <= innerWidth),
                };
              });
              assert.ok(layout.visible, `${selector} visible in ${theme} ${viewport.width}px JS=${javaScriptEnabled}: ${JSON.stringify(layout)}`);
            }
            const prBox = await doneHead.locator('.subject > a').boundingBox();
            const relBox = await doneHead.locator('.release-target > a').boundingBox();
            const kindBox = await doneHead.locator('.command-kind').boundingBox();
            assert.ok(relBox.y >= prBox.y + prBox.height - 1 || relBox.x >= prBox.x + prBox.width - 1, `${theme}: PR and Release links must not overlap`);
            assert.ok(kindBox.y >= relBox.y + relBox.height - 1 || kindBox.x >= relBox.x + relBox.width - 1, `${theme}: Release link and command-kind must not overlap`);
            assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false, `${theme}: page horizontal overflow`);
          }
        }

        if (javaScriptEnabled) {
          await doneHead.getByRole('button', { name: 'Copy', exact: true }).click();
          await doneHead.locator('[data-copy-status]').filter({ hasText: 'Copied.' }).waitFor();
          const copied = await page.evaluate(() => navigator.clipboard.readText());
          assert.ok(copied.includes('https://github.com/acme/widgets/pull/18'), copied);
          assert.ok(copied.includes('Release v0.2.0 (https://github.com/acme/widgets/releases/tag/v0.2.0)'), copied);

          // Live SSE update adds Release v0.1.8 when release_url arrives on an existing row.
          await replaceRecord(unlinkedPath, releaseRecord('release-20261115T060000', {
            outcome: 'merged',
            cause: null,
            pull_request: 'https://github.com/acme/widgets/pull/16',
            release_url: 'https://github.com/acme/widgets/releases/tag/v0.1.8',
          }));
          await unlinkedHead.locator('.release-target > a').getByText('Release v0.1.8', { exact: true }).waitFor();
          await replaceRecord(unlinkedPath, releaseRecord('release-20261115T060000', {
            outcome: 'merged',
            cause: null,
            pull_request: 'https://github.com/acme/widgets/pull/16',
          }));
        }

        await page.goto(`${origin}/?section=needs-you`);
        const needsHead = page.locator('#inbox .command[data-command*="release-needs-you.command.json"] > .row-head');
        assert.equal(
          await needsHead.locator('.subject > a').getAttribute('href'),
          'https://github.com/acme/widgets/pull/17'
        );
        assert.equal(
          await needsHead.locator('.subject .release-target > a').getAttribute('href'),
          'https://github.com/acme/widgets/releases/tag/v0.1.9'
        );
        assert.equal(
          await needsHead.locator('.subject .release-target > a').textContent(),
          'Release v0.1.9'
        );
        assert.equal(await needsHead.getByText('Release run', { exact: true }).count(), 1);
        await page.close();
      }
    }
  } finally {
    await Promise.all([donePath, needsPath, unlinkedPath].map(path => rm(path, { force: true })));
  }
});

test('a failed Dismiss after a live refresh restores the server-rendered row', async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  const waiting = '#inbox > [data-group="needs you"] .command';
  const row = page.locator(waiting).first();
  const command = await row.getAttribute('data-command');
  const recordPath = await row.locator(':scope > .row-head form[data-dismiss] [name="command"]').inputValue();
  const original = await readFile(recordPath, 'utf8');
  let release;
  const held = new Promise(resolve => { release = resolve; });
  await page.route(`${origin}/dismiss`, async route => {
    await held;
    await route.fulfill({ status: 409, body: 'Please retry Dismiss' });
  });
  try {
    await row.getByRole('button', { name: 'Dismiss', exact: true }).click();
    await page.waitForFunction(({ sel, cmd }) => ![...document.querySelectorAll(sel)].some(r => r.dataset.command === cmd), { sel: waiting, cmd: command });
    const updated = JSON.parse(original);
    updated.cause = 'Server cause while Dismiss is held';
    await replaceRecord(recordPath, JSON.stringify(updated));
    await page.waitForFunction(() => window.__refreshSeen = true).catch(() => {});
    await page.waitForTimeout(500);
    release();
    const restored = page.locator(`${waiting}[data-command="${command}"]`);
    await restored.waitFor();
    await restored.locator('form[data-dismiss]').getByText('Could not save the dismissal: Please retry Dismiss', { exact: true }).waitFor();
    assert.ok((await restored.textContent()).includes('Server cause while Dismiss is held'));
  } finally {
    release();
    await page.unrouteAll({ behavior: 'wait' });
    await replaceRecord(recordPath, original);
  }
});

test('a failed Dismiss returns focus to the restored row', async t => {
  const page = await pageFor(t);
  await page.goto(origin);
  const waiting = '#inbox > [data-group="needs you"] .command';
  const row = page.locator(waiting).first();
  const command = await row.getAttribute('data-command');
  await page.route(`${origin}/dismiss`, route => route.fulfill({ status: 409, body: 'Please retry Dismiss' }));
  try {
    await row.getByRole('button', { name: 'Dismiss', exact: true }).click();
    const restored = page.locator(`${waiting}[data-command="${command}"]`);
    await restored.locator('form[data-dismiss]').getByText('Could not save the dismissal: Please retry Dismiss', { exact: true }).waitFor();
    const focus = await page.evaluate(cmd => ({
      current: document.querySelector('.command[aria-current="true"]')?.dataset.command,
      activeInRestored: document.querySelector(`.command[data-command="${cmd}"]`)?.contains(document.activeElement),
    }), command);
    assert.equal(focus.current, command);
    assert.equal(focus.activeInRestored, true);
  } finally {
    await page.unrouteAll({ behavior: 'wait' });
  }
});
