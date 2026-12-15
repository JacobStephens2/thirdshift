const assert = require('node:assert/strict');
const { test: independentTest } = require('node:test');
const { setTimeout: delay } = require('node:timers/promises');
const { consoleTests } = require('../console-fixture.cjs');

const { before, test, startConsole } = consoleTests();
const scenario = process.env.FIXTURE_SCENARIO;
let fixtures;
before(async () => {
  const count = scenario === 'kill-three' ? 3 : 1;
  fixtures = await Promise.all(Array.from({ length: count }, () => startConsole({ env: process.env })));
});

if (scenario !== 'move') {
  test('the active test loses its fixture', async t => {
    const [first] = fixtures;
    assert.equal(await (await fetch(first.origin)).text(), 'fixture');
    for (const { pid, origin } of fixtures) {
      t.diagnostic(`killing fixture PID ${pid} at ${origin}`);
      process.kill(pid, 'SIGKILL');
    }
    const deadline = Date.now() + 10000;
    for (const { pid } of fixtures) {
      for (;;) {
        try { process.kill(pid, 0); }
        catch (error) {
          if (error.code === 'ESRCH') break;
          throw error;
        }
        assert.ok(Date.now() < deadline, 'fixture did not exit');
        await delay(25);
      }
    }
    await fetch(first.origin).catch(error => { throw error.cause; });
  });
}

test('first later fixture test', () => assert.fail('lost fixture was used'));
test('second later fixture test', () => assert.fail('lost fixture was used again'));
independentTest('independent test still runs', () => {});
