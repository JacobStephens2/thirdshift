const assert = require('node:assert/strict');
const { test: independentTest } = require('node:test');
const { setTimeout: delay } = require('node:timers/promises');
const { consoleTests } = require('../console-fixture.cjs');

const { before, test, startConsole } = consoleTests();
const scenario = process.env.FIXTURE_SCENARIO;
let server;
before(async () => { server = await startConsole({ env: process.env }); });

if (scenario === 'kill') {
  test('the active test loses its fixture', async t => {
    assert.equal(await (await fetch(server.origin)).text(), 'fixture');
    t.diagnostic(`killing fixture PID ${server.pid} at ${server.origin}`);
    process.kill(server.pid, 'SIGKILL');
    const deadline = Date.now() + 10000;
    for (;;) {
      try { process.kill(server.pid, 0); }
      catch (error) {
        if (error.code === 'ESRCH') break;
        throw error;
      }
      assert.ok(Date.now() < deadline, 'fixture did not exit');
      await delay(25);
    }
    await fetch(server.origin).catch(error => { throw error.cause; });
  });
}

test('first later fixture test', () => assert.fail('lost fixture was used'));
test('second later fixture test', () => assert.fail('lost fixture was used again'));
independentTest('independent test still runs', () => {});
