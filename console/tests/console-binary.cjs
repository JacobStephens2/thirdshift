const { execFileSync } = require('node:child_process');
const { constants, copyFileSync, mkdtempSync, rmSync } = require('node:fs');
const { constants: { signals }, tmpdir } = require('node:os');
const { join, resolve } = require('node:path');

const SNAPSHOT_ENV = 'THIRDSHIFT_TEST_CONSOLE_SNAPSHOT';
// Tests may point TMPDIR at a directory they later remove. Keep the snapshot
// in the temporary directory the process started with.
const SNAPSHOT_PARENT = tmpdir();

function buildBinary() {
  const configured = process.env.THIRDSHIFT_BINARY;
  if (configured === undefined) return resolve(__dirname, '../../target/debug/thirdshift');
  if (configured.includes('/')) return resolve(configured);
  // Resolve a bare override before a fixture supplies its own PATH.
  return resolve(execFileSync('/bin/sh', ['-c', 'command -v -- "$1"', 'sh', configured], { encoding: 'utf8' }).trim());
}

function snapshotBinary() {
  const source = buildBinary();
  const directory = mkdtempSync(join(SNAPSHOT_PARENT, 'thirdshift-console-binary-'));
  const path = join(directory, 'thirdshift');
  const dispose = () => rmSync(directory, { recursive: true, force: true });
  try {
    copyFileSync(source, path, constants.COPYFILE_FICLONE);
    return { path, dispose };
  } catch (error) {
    dispose();
    throw error;
  }
}

let standalone;
function consoleBinary() {
  const shared = process.env[SNAPSHOT_ENV];
  if (shared) return shared;
  if (!standalone) {
    process.once('exit', () => standalone?.dispose());
    for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
      process.once(signal, () => process.exit(128 + signals[signal]));
    }
    standalone = snapshotBinary();
  }
  return standalone.path;
}

module.exports = { buildBinary, consoleBinary, snapshotBinary, SNAPSHOT_ENV };
