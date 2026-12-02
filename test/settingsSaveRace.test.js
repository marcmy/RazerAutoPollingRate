const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function harness() {
  const source = fs.readFileSync(path.join(__dirname, '../src/settings.html'), 'utf8');
  const extract = (start, end) => {
    const a = source.indexOf(start);
    const b = source.indexOf(end, a);
    assert.ok(a >= 0 && b > a);
    return source.slice(a, b);
  };
  const calls = [], statuses = [];
  const state = {
    settings: {}, rules: [], gameFolders: [], gameMetadata: [],
    saveTimer: null, saveRevision: 0, savePromise: null,
  };
  const ctx = vm.createContext({
    state, setTimeout, clearTimeout,
    setStatus: (message, error) => statuses.push({ message, error }),
    renderGames() {},
    readSettingsFromForm: () => ({ autoDetectGames: true }),
    window: { settingsApi: { save: (payload) => new Promise((resolve, reject) => {
      calls.push({ payload: structuredClone(payload), resolve, reject });
    }) } },
  });
  vm.runInContext(extract('    function scheduleSave(', '    function switchPage(') +
    extract('    async function flushSave(', '    function renderLibraries('), ctx);
  return { state, calls, statuses, schedule: ctx.scheduleSave, flush: ctx.flushSave };
}

const tick = () => new Promise((resolve) => setImmediate(resolve));
const success = (call) => call.resolve({ ok: true, ...call.payload });

test('in-flight response cannot discard newer rules, folders or metadata', async () => {
  const h = harness();
  h.state.rules.push({ target: 'first.exe', pollingRate: 1000 });
  const first = h.flush();
  await tick();
  assert.equal(h.calls.length, 1);
  h.state.rules.push({ target: 'second.exe', pollingRate: 4000, turboMode: true });
  h.state.gameFolders.push('D:/Games');
  h.state.gameMetadata.push({ id: 'second', customName: 'Second' });
  h.schedule(180);
  success(h.calls[0]);
  await tick();
  assert.equal(h.calls.length, 2);
  assert.equal(h.calls[1].payload.rules.length, 2);
  assert.equal(h.calls[1].payload.rules[1].turboMode, true);
  assert.deepEqual(h.calls[1].payload.gameFolders, ['D:/Games']);
  assert.equal(h.calls[1].payload.gameMetadata[0].customName, 'Second');
  success(h.calls[1]);
  assert.equal(await first, true);
  assert.equal(h.state.rules.length, 2);
});

test('flush waits for queued edits even after an obsolete failure', async () => {
  const h = harness();
  const first = h.flush();
  await tick();
  h.state.gameFolders.push('E:/Games');
  const second = h.flush();
  let finished = false;
  second.then(() => { finished = true; });
  h.calls[0].resolve({ ok: false, warnings: ['old failure'] });
  await tick();
  assert.equal(finished, false);
  assert.equal(h.calls.length, 2);
  assert.deepEqual(h.calls[1].payload.gameFolders, ['E:/Games']);
  success(h.calls[1]);
  assert.equal(await first, true);
  assert.equal(await second, true);
  assert.equal(h.state.savePromise, null);
});

test('latest failure is reported and uninitialized state cannot save', async () => {
  const h = harness();
  h.state.settings = null;
  h.schedule(0);
  assert.equal(await h.flush(), false);
  assert.equal(h.calls.length, 0);
  h.state.settings = {};
  const pending = h.flush();
  await tick();
  h.calls[0].reject(new Error('write failed'));
  assert.equal(await pending, false);
  assert.equal(h.calls.length, 1);
  assert.equal(h.statuses.at(-1).message, 'write failed');
});
