const { test } = require('node:test');
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const { mkdtemp, mkdir, rm, writeFile } = require('node:fs/promises');
const { createServer } = require('node:http');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { consoleBinary } = require('./console-binary.cjs');
const { testFixtures } = require('./console-fixture.cjs');

async function homes(t, names) {
  const root = await mkdtemp(join(tmpdir(), 'thirdshift-remote-regressions-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  return Promise.all(names.map(async name => {
    const home = join(root, name);
    await mkdir(join(home, '.thirdshift'), { recursive: true });
    await writeFile(join(home, '.thirdshift/config.toml'), '[console]\nport = 0\n');
    return home;
  }));
}

test('remote Peek fetches at most a 4 KiB log tail', async t => {
  const fixtures = testFixtures(t);
  const [home] = await homes(t, ['caller']);
  const log = 'x'.repeat(1024 * 1024) + '\nlast remote line\n';
  let servedLogBytes = 0;
  const remote = createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1');
    response.setHeader('Content-Type', 'application/json');
    if (url.pathname === '/api/v1/peek') {
      response.end(JSON.stringify({ version: 1, command: {
        kind: 'Run', repository: 'acme/widgets', name: 'fixture', state: 'ended', outcome: 'failed',
      } }));
    } else if (url.pathname === '/api/v1/log') {
      const contents = url.searchParams.get('tail') === 'true' ? log.slice(-4096) : log;
      servedLogBytes += Buffer.byteLength(contents);
      response.end(JSON.stringify({ version: 1, contents }));
    } else {
      response.writeHead(404).end();
    }
  });
  await new Promise(resolve => remote.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    remote.closeAllConnections();
    return new Promise(resolve => remote.close(resolve));
  });
  await writeFile(join(home, '.thirdshift/config.toml'),
    `[console]\nport = 0\nfleet = [{name = "remote", address = "http://127.0.0.1:${remote.address().port}"}]\n`);
  await writeFile(join(home, '.thirdshift/credentials.toml'), '[fleet]\nremote = "fixture"\n', { mode: 0o600 });
  const caller = await fixtures.startConsole({ env: { ...process.env, HOME: home } });
  const response = await fetch(`${caller.origin}/peek?machine=remote&command=widgets%237`, { signal: AbortSignal.timeout(15000) });
  assert.equal(response.status, 200);
  assert.match(await response.text(), /last remote line/);
  assert.ok(servedLogBytes <= 4096, `remote preview fetched ${servedLogBytes} bytes; documented budget is 4096`);
});

for (const [name, utf8] of [
  ['remote child Ticket rows open the exact owning record', false],
  ['remote preview preserves normalized UTF-8 text', true],
]) {
  test(name, async t => {
    const fixtures = testFixtures(t);
    const [callerHome, ownerHome] = await homes(t, ['caller', 'owner']);
    const logs = join(ownerHome, '.thirdshift/logs/acme/widgets/commands/issue');
    await mkdir(logs, { recursive: true });
    const parentPath = join(logs, '7-fixture.command.json');
    const childPath = join(logs, '7-fixture.command.issue-99.child.json');
    const now = new Date().toISOString();
    const base = {
      version: 1, repository: 'acme/widgets', hostname: 'fixture', process_id: 0, process_start: 'gone',
      harness: 'codex', started_at: now, ended_at: now, session_log: null, outcome: 'failed',
    };
    const issue = (number, title) => ({ number, title, url: `https://github.com/acme/widgets/issues/${number}` });
    await writeFile(parentPath, JSON.stringify({
      ...base, name: 'parent', kind: 'Spec run', issue: issue(7, 'Parent issue'),
      stages: [{ name: 'Tickets', began_at: now }],
    }));
    await writeFile(childPath, JSON.stringify({
      ...base, kind: 'Run', name: 'child', parent_record: parentPath, issue: issue(99, 'Child issue'),
      stages: [{ name: 'implement', began_at: now }],
    }));
    const output = utf8
      ? Buffer.concat([Buffer.from('IMPORTANT failure cause: '), Buffer.alloc(2000, 0xff), Buffer.from('\nlast remote line\n')])
      : 'Command output\n';
    await writeFile(join(logs, '7-fixture.log'), output);

    const env = home => ({ ...process.env, HOME: home, THIRDSHIFT_FLEET_INTERVAL_MS: '100' });
    const cli = (home, args, input) => execFileSync(consoleBinary(), args, { env: env(home), input, encoding: 'utf8' });
    const owner = await fixtures.startConsole({ env: env(ownerHome) });
    const token = cli(ownerHome, ['console', 'token', 'create', 'caller']).trim();
    cli(callerHome, ['console', 'fleet', 'add', 'remote', owner.origin], token + '\n');
    const caller = await fixtures.startConsole({ env: env(callerHome) });
    const subscription = new AbortController();
    t.after(() => subscription.abort());
    const events = await fetch(`${caller.origin}/events`, {
      signal: AbortSignal.any([subscription.signal, AbortSignal.timeout(20000)]),
    });
    assert.equal(events.status, 200);

    const deadline = Date.now() + 15000;
    let row;
    for (;;) {
      const inbox = await fetch(caller.origin, { signal: AbortSignal.timeout(5000) });
      assert.equal(inbox.status, 200);
      const html = await inbox.text();
      const rows = html.match(/<li class="command[^>]*>/g) ?? [];
      row = rows.find(value => value.includes('data-machine="remote"') && value.includes('::child'));
      if (row) break;
      assert.ok(Date.now() < deadline, `remote child Ticket row never appeared: ${rows.join('\n')}`);
      await delay(50);
    }
    const path = row.match(/data-peek="([^"]+)"/)[1].replace(/&(?:amp|#38|#x26);/g, '&');
    const ownerPath = '/peek?' + new URLSearchParams({ command: childPath + '::child' });
    const local = await fetch(owner.origin + ownerPath, { signal: AbortSignal.timeout(10000) });
    const remote = await fetch(caller.origin + path, { signal: AbortSignal.timeout(10000) });
    assert.equal(local.status, 200);
    assert.equal(remote.status, 200, 'a remote child Ticket row must open its own details in place');
    const remoteHtml = await remote.text();
    assert.match(remoteHtml, /Child issue/);
    if (utf8) {
      const preview = html => html.match(/aria-label="Recent Command output"[\s\S]*?<pre>([\s\S]*?)<\/pre>/)[1];
      assert.equal(preview(remoteHtml), preview(await local.text()), 'remote preview must match the owning Console at UTF-8 tail boundaries');
    } else {
      await local.body.cancel();
    }
  });
}
