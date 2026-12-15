const fs = require('node:fs');
const copy = fs.copyFileSync;

fs.copyFileSync = (...args) => {
  copy(...args);
  process.kill(process.pid, 'SIGTERM');
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 100);
};
