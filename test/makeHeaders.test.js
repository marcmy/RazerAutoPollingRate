const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');

function harness(t, body, checksumBody = body) {
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rapr-header-test-'));
  t.after(() => fs.rmSync(cacheDir, { recursive: true, force: true }));
  const fileName = 'node-v45.4.1-headers.tar.gz';
  const digest = crypto.createHash('sha256').update(checksumBody).digest('hex');
  const calls = [];
  const source = fs.readFileSync(path.join(__dirname, '../scripts/make.js'), 'utf8');
  const start = source.indexOf('function prepareVerifiedArtifact(');
  const end = source.indexOf('function prepareElectronZip(', start);
  assert.ok(start >= 0 && end > start);
  const ctx = vm.createContext({
    fs, path, console: { log() {} },
    sha256: (p) => crypto.createHash('sha256').update(fs.readFileSync(p)).digest('hex'),
    downloadWithRetries: (url, destination) => {
      calls.push(url);
      fs.writeFileSync(destination, url.endsWith('SHASUMS256.txt')
        ? digest + '  ' + fileName + '\n' : body);
    },
  });
  vm.runInContext(source.slice(start, end), ctx);
  return {
    calls, file: path.join(cacheDir, fileName),
    prepare: () => ctx.prepareVerifiedArtifact('https://example.invalid', cacheDir, fileName),
  };
}

test('verified headers reuse a valid cache and replace corrupt cached bytes', (t) => {
  const h = harness(t, 'correct header archive');
  assert.equal(h.prepare(), h.file);
  assert.equal(h.calls.length, 2);
  assert.equal(h.prepare(), h.file);
  assert.equal(h.calls.length, 3); // checksum list refreshed, archive reused
  fs.writeFileSync(h.file, 'corrupt');
  assert.equal(h.prepare(), h.file);
  assert.equal(h.calls.length, 5);
  assert.equal(fs.readFileSync(h.file, 'utf8'), 'correct header archive');
});

test('mismatched downloaded headers fail closed and are removed', (t) => {
  const h = harness(t, 'bad download', 'expected bytes');
  assert.throws(h.prepare, /SHA256 mismatch/);
  assert.equal(fs.existsSync(h.file), false);
});
