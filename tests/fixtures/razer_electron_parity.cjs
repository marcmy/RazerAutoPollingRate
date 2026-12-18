'use strict';
// Regenerates the Electron 3b02d8c reference transcript pinned by
// tests/razer_electron_parity.rs (ELECTRON_TRANSCRIPT_SHA256).
//
//   git archive 3b02d8c src/lib | tar -x -C <ref>
//   mkdir -p <ref>/node_modules/usb
//   echo "module.exports = { WebUSB: class {} };" > <ref>/node_modules/usb/index.js
//   node tests/fixtures/razer_electron_parity.cjs <ref> > electron.txt
//   sha256sum electron.txt
//
// Drives Electron's razer.js through every model x transport x start-rate x
// target-rate scenario against a scripted device and prints one canonical
// transcript line per scenario.
const path = require('path');
const root = path.resolve(process.argv[2] || '.');
const { createRazerBackend } = require(path.join(root, 'src/lib/mouseBackends/razer'));
const { dongles } = require(path.join(root, 'src/lib/devices'));
const RATES = [125, 250, 500, 1000, 2000, 4000, 8000];
const BYTE = { 8000: 0x01, 4000: 0x02, 2000: 0x04, 1000: 0x08, 500: 0x10, 250: 0x20, 125: 0x40 };
const hex = (bytes) => Buffer.from(bytes).toString('hex');
const h4 = (n) => n.toString(16).padStart(4, '0');

// Scripted device shared by both transports. `mode`:
//   normal  - stage 2 (arg0=0x01) commits the rate
//   ignore  - device never commits writes
//   flaky2  - first two 0xC0 replies carry an unknown rate byte (0x00)
//   flaky3  - every 0xC0 reply carries an unknown rate byte
function makeDevice(startRate, mode) {
  let state = BYTE[startRate];
  let last = Buffer.alloc(90);
  let badReads = mode === 'flaky2' ? 2 : (mode === 'flaky3' ? Infinity : 0);
  return {
    set(packet) {
      last = Buffer.from(packet);
      if (mode !== 'ignore' && last[6] === 0x00 && last[7] === 0x40 && last[8] === 0x01) state = last[9];
    },
    get() {
      const reply = Buffer.from(last);
      if (last[6] === 0x00 && last[7] === 0xC0) {
        if (badReads > 0) { badReads -= 1; reply[9] = 0x00; } else reply[9] = state;
      }
      return reply;
    },
  };
}

async function runScenario(pid, transport, startRate, targetRate, mode) {
  const iface = dongles[pid].interfaceIndex ?? 0;
  const ops = [];
  const dev = makeDevice(startRate, mode);
  const path = `\\\\?\\hid#vid_1532&pid_${h4(pid)}&mi_${iface.toString(16).padStart(2, '0')}#7&1&0000#{4d1e55b2}`;

  const hidApi = {
    async devicesAsync() {
      return transport === 'hid'
        ? [{ vendorId: 0x1532, productId: pid, path, interface: iface, usagePage: 0x0001, usage: 0x0002, serialNumber: '' }]
        : [];
    },
    HIDAsync: {
      async open() {
        return {
          async sendFeatureReport(arr) {
            ops.push(`SF:${arr.length}:${hex(arr)}`);
            if (arr[0] !== 0) throw new Error('bad report id');
            dev.set(arr.slice(1, 91));
            return arr.length;
          },
          async getFeatureReport(id, len) {
            ops.push(`GF:${id}:${len}`);
            return [0, ...dev.get()];
          },
          async close() {},
        };
      },
    },
  };
  const usbDevice = {
    vendorId: 0x1532, productId: pid, productName: null, serialNumber: null,
    configuration: { interfaces: [{ interfaceNumber: iface }] },
    async open() {}, async selectConfiguration() {}, async claimInterface() {}, async releaseInterface() {}, async close() {},
    async controlTransferOut(s, data) {
      ops.push(`CO:${s.requestType}:${s.recipient}:${s.request}:${s.value}:${s.index}:${hex(data)}`);
      dev.set(data);
      return { status: 'ok' };
    },
    async controlTransferIn(s, len) {
      ops.push(`CI:${s.requestType}:${s.recipient}:${s.request}:${s.value}:${s.index}:${len}`);
      const payload = Uint8Array.from(dev.get());
      return { status: 'ok', data: new DataView(payload.buffer) };
    },
  };
  const createWebUsb = (devicesFound) => ({
    async requestDevice() {
      const selected = devicesFound([usbDevice]);
      if (!selected) { const e = new Error('none'); e.name = 'NotFoundError'; throw e; }
      return selected;
    },
  });

  const backend = createRazerBackend({
    platform: 'win32', hidApi, inspectHidCaps: async () => ({ featureReportByteLength: 91 }),
    createWebUsb, sleep: async () => {}, preferredProductId: pid, preferredSerialNumber: null,
  });
  let result;
  try {
    await backend.discover();
    await backend.open();
    let rate = await backend.getPollingRate();
    if (rate !== targetRate) rate = await backend.setPollingRate(targetRate);
    result = String(rate);
  } catch (error) {
    result = 'ERR';
  } finally {
    await backend.close();
  }
  return `pid=${h4(pid)} t=${transport} mode=${mode} start=${startRate} target=${targetRate} | ${ops.join(' | ')} | result=${result}`;
}

(async () => {
  const lines = [];
  const pids = Object.keys(dongles).map(Number).sort((a, b) => a - b);
  for (const pid of pids) {
    for (const transport of ['hid', 'winusb']) {
      for (const start of RATES) for (const target of RATES) lines.push(await runScenario(pid, transport, start, target, 'normal'));
      for (const mode of ['ignore', 'flaky2', 'flaky3']) lines.push(await runScenario(pid, transport, 1000, 8000, mode));
    }
  }
  process.stdout.write(lines.join('\n') + '\n');
})();
