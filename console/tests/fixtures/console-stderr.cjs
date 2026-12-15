const { test } = require('node:test');
const { testFixtures } = require('../console-fixture.cjs');

test('a running fixture forwards its stderr', async t => {
  await testFixtures(t).startConsole({ env: process.env });
});
