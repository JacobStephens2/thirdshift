#!/usr/bin/env node
const { createServer } = require('node:http');
const { once } = require('node:events');

async function listen() {
  const server = createServer((_, response) => response.end('fixture'));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return { server, origin: `http://127.0.0.1:${server.address().port}` };
}

async function main() {
  const first = await listen();
  process.stderr.write('discard this old stderr line\n' + 'x'.repeat(8192) + '\n');
  process.stderr.write('fixture stderr sentinel\n');
  if (process.env.FIXTURE_SCENARIO === 'move') {
    const next = await listen();
    first.server.close();
    process.stdout.write(`${first.origin}\n${next.origin}\n`);
  } else {
    console.log(first.origin);
  }
}

main().catch(error => { throw error; });
