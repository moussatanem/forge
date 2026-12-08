// Offscreen screenshots of the fixture preview (never shown on the display).
//
//   pnpm exec vite build --config preview/vite.config.mts
//   electron preview/capture.mjs <outDir> [views...]      (views: detail agents inbox new diff)
//
// Uses the app window's security settings (sandbox, contextIsolation, no node), no preload: the
// preview installs its own FakeBridge.
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { app, BrowserWindow } from 'electron';

const [outDir, ...rest] = process.argv.slice(2);
const views = rest.length > 0 ? rest : ['detail', 'agents', 'inbox', 'new', 'diff'];
if (!outDir) {
  console.error('usage: electron preview/capture.mjs <outDir> [views...]');
  process.exit(2);
}
const index = pathToFileURL(join(import.meta.dirname, 'dist', 'index.html')).href;
const userData = mkdtempSync(join(tmpdir(), 'forge-preview-'));
app.setPath('userData', userData);
app.enableSandbox();
// Windows are captured one after another; closing one must not quit the app.
app.on('window-all-closed', () => undefined);

function quit(code) {
  rmSync(userData, { recursive: true, force: true });
  app.exit(code);
}

async function capture(view) {
  const win = new BrowserWindow({
    width: 1440,
    height: 900,
    show: false,
    backgroundColor: '#0b0d10',
    webPreferences: {
      offscreen: true,
      sandbox: true,
      contextIsolation: true,
      nodeIntegration: false,
    },
  });
  win.webContents.on('console-message', (e) => {
    if (e.level === 'error') console.error(`[${view}] ${e.message}`);
  });
  await win.loadURL(`${index}#${view}`);
  // Let fetches settle and a few frames paint.
  await new Promise((r) => setTimeout(r, 1200));
  const img = await win.webContents.capturePage();
  const file = join(outDir, `preview-${view}.png`);
  writeFileSync(file, img.toPNG());
  console.log(file);
  win.destroy();
}

app
  .whenReady()
  .then(async () => {
    for (const v of views) await capture(v);
    quit(0);
  })
  .catch((err) => {
    console.error(err);
    quit(1);
  });
