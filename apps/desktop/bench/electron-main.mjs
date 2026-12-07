// Spike A: Electron runner for the renderer benchmark (dev-only, not shipped).
// Usage (normally via run.mjs):
//   FORGE_BENCH_URL=http://127.0.0.1:PORT/?renderer=webgl FORGE_BENCH_OUT=out.json \
//     electron --ozone-platform=wayland bench/electron-main.mjs
// Uses the same security settings as the real app window (sandbox, contextIsolation, no
// preload); results are pulled with executeJavaScript, so no IPC bridge is needed.
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { app, BrowserWindow } from 'electron';

const url = process.env.FORGE_BENCH_URL;
const outPath = process.env.FORGE_BENCH_OUT;
const timeoutMs = Number(process.env.FORGE_BENCH_TIMEOUT_MS ?? 600000);
const [winWidth, winHeight] = (process.env.FORGE_BENCH_WINDOW ?? '1200x820').split('x').map(Number);

if (!url || !outPath) {
  console.error('FORGE_BENCH_URL and FORGE_BENCH_OUT are required');
  process.exit(2);
}

// Throwaway profile: never touch the user's ~/.config/Electron.
const userData = mkdtempSync(join(tmpdir(), 'forge-bench-'));
app.setPath('userData', userData);
/** app.exit() skips process 'exit' handlers, so clean up explicitly. */
function quit(code) {
  rmSync(userData, { recursive: true, force: true });
  app.exit(code);
}

app.commandLine.appendSwitch('js-flags', '--expose-gc');
app.enableSandbox();

function metrics() {
  return app.getAppMetrics().map((m) => ({
    type: m.type,
    pid: m.pid,
    workingSetMb: m.memory.workingSetSize / 1024,
    privateMb: m.memory.privateBytes !== undefined ? m.memory.privateBytes / 1024 : null,
  }));
}

function totalMb(list) {
  return list.reduce((acc, m) => acc + m.workingSetMb, 0);
}

async function main() {
  await app.whenReady();
  const timer = setTimeout(() => {
    console.error('bench timed out');
    quit(3);
  }, timeoutMs);

  const win = new BrowserWindow({
    width: winWidth || 1200,
    height: winHeight || 820,
    // Same pattern as the real app window (src/main): map the window once it has content.
    // The window must stay visible for the whole run: GNOME/Mutter withholds frame callbacks
    // from occluded windows, which stalls requestAnimationFrame. Use --headless-compositor in
    // run.mjs to get a private, always-visible virtual monitor.
    show: false,
    backgroundColor: '#0b0d10',
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      backgroundThrottling: false,
      spellcheck: false,
    },
  });
  win.once('ready-to-show', () => {
    win.show();
  });
  await win.loadURL(url);
  win.focus();
  // Let the compositor settle before sampling the baseline.
  await new Promise((r) => setTimeout(r, 1500));
  const baseline = metrics();
  const result = await win.webContents.executeJavaScript('window.forgeBench.run()', true);
  const after = metrics();
  const gpuFeatureStatus = app.getGPUFeatureStatus();
  const gpuInfo = await app.getGPUInfo('basic').catch(() => null);

  const report = {
    harness: {
      engine: 'electron',
      electron: process.versions.electron,
      chrome: process.versions.chrome,
      platform: process.platform,
      arch: process.arch,
      ozonePlatform: app.commandLine.getSwitchValue('ozone-platform') || 'default',
      sessionType: process.env.XDG_SESSION_TYPE ?? null,
      osSandbox: process.env.FORGE_BENCH_OS_SANDBOX ?? 'enabled',
      gpuFeatureStatus,
      gpuInfo,
    },
    processMemory: {
      baselineTotalMb: totalMb(baseline),
      afterTotalMb: totalMb(after),
      baseline,
      after,
    },
    result,
  };
  writeFileSync(outPath, JSON.stringify(report, null, 2));
  clearTimeout(timer);
  quit(0);
}

main().catch((err) => {
  console.error(err);
  quit(1);
});
