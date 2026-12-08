// Electron smoke test: real app, real forged, real shell.
//
//   cargo build -p forged && pnpm --filter @forge/desktop test:e2e
//
// Starts its own forged in a throwaway FORGE_RUNTIME_DIR (the app then finds it through the
// "already running" path), opens a second tab and a split, runs `echo forge-smoke`, quits the
// app, relaunches it and checks the layout and the session's output were restored. The daemon
// is stopped at the end.
//
// The window is never shown on the user's display: on Linux the test re-runs itself under
// `xvfb-run` when available; otherwise (and always) the app runs with FORGE_E2E=1, which keeps
// its window offscreen (never shown) while it still renders for screenshots.
//
// Env: FORGE_DAEMON_BIN (default <repo>/target/debug/forged), FORGE_E2E_SCREENSHOT=<png path>,
// FORGE_E2E_NO_SANDBOX=1 (pass --no-sandbox when AppArmor blocks unpackaged Electron),
// FORGE_E2E_SHELL (default /bin/sh, so the user's shell config cannot interfere).
import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { _electron as electron } from 'playwright-core';

const require = createRequire(import.meta.url);
const here = dirname(fileURLToPath(import.meta.url));
const appDir = resolve(here, '..');
const repo = resolve(appDir, '..', '..');
const daemonBin = process.env.FORGE_DAEMON_BIN ?? join(repo, 'target', 'debug', 'forged');
const keys = {
  newTab: process.platform === 'darwin' ? 'Meta+T' : 'Control+Shift+T',
  splitRight: process.platform === 'darwin' ? 'Meta+D' : 'Control+Shift+D',
};

/** On Linux, re-exec under a virtual X server if xvfb-run exists. Returns true if it did. */
function reexecUnderXvfb() {
  if (process.platform !== 'linux' || process.env.FORGE_E2E_XVFB === '1') return false;
  if (spawnSync('sh', ['-c', 'command -v xvfb-run'], { stdio: 'ignore' }).status !== 0) {
    return false;
  }
  const env = { ...process.env, FORGE_E2E_XVFB: '1' };
  delete env.WAYLAND_DISPLAY;
  const r = spawnSync(
    'xvfb-run',
    [
      '--auto-servernum',
      '--server-args=-screen 0 1280x800x24',
      process.execPath,
      fileURLToPath(import.meta.url),
    ],
    { stdio: 'inherit', env },
  );
  process.exit(r.status ?? 1);
}

function log(msg) {
  console.log(`[e2e] ${msg}`);
}

function startDaemon(runtimeDir) {
  return new Promise((resolvePromise, reject) => {
    const child = spawn(daemonBin, [], {
      env: {
        ...process.env,
        FORGE_RUNTIME_DIR: runtimeDir,
        SHELL: process.env.FORGE_E2E_SHELL ?? '/bin/sh',
        FORGE_LOG_STDERR: '0',
      },
      stdio: ['ignore', 'pipe', 'inherit'],
    });
    let out = '';
    child.on('error', reject);
    child.on('exit', (code) => {
      reject(new Error(`forged exited early with code ${String(code)}`));
    });
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (chunk) => {
      out += chunk;
      const line = out.split('\n').find((l) => l.includes('"event":"ready"'));
      if (line !== undefined) {
        child.removeAllListeners('exit');
        resolvePromise({ child, ready: JSON.parse(line) });
      }
    });
  });
}

async function launchApp(runtimeDir) {
  const args = [];
  if (process.env.FORGE_E2E_NO_SANDBOX === '1') args.push('--no-sandbox');
  args.push(appDir);
  const app = await electron.launch({
    executablePath: require('electron'),
    args,
    env: {
      ...process.env,
      FORGE_RUNTIME_DIR: runtimeDir,
      FORGE_DAEMON_BIN: daemonBin,
      FORGE_E2E: '1',
    },
  });
  const page = await app.firstWindow();
  await page
    .getByTestId('connection-status')
    .filter({ hasText: 'Connected' })
    .waitFor({ timeout: 20_000 });
  return { app, page };
}

// Runs in the renderer, where the app installs `__forgeE2E` (see src/renderer/src/main.tsx).
const screens = (page) => page.evaluate(() => globalThis.__forgeE2E.screens());

async function waitFor(what, fn, timeoutMs = 15_000) {
  const end = Date.now() + timeoutMs;
  let last;
  while (Date.now() < end) {
    last = await fn();
    if (last) return last;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`timed out waiting for ${what}`);
}

function assert(cond, msg) {
  if (!cond) throw new Error(`assertion failed: ${msg}`);
}

/** Lines that are exactly the echo output (not the command line that contains it). */
function outputLines(text) {
  return text.split('\n').filter((l) => l.trim() === 'forge-smoke').length;
}

async function main() {
  const runtimeDir = mkdtempSync(join(tmpdir(), 'forge-e2e-'));
  log(`runtime dir ${runtimeDir}`);
  const { child: daemon, ready } = await startDaemon(runtimeDir);
  log(`forged ${ready.daemonVersion} pid ${String(ready.pid)}`);
  let app;
  try {
    // First run: build a layout.
    ({ app } = await launchApp(runtimeDir));
    let page = await app.firstWindow();
    await waitFor('first shell prompt', async () => {
      const s = Object.values(await screens(page));
      return s.length === 1 && s[0].trim().length > 0;
    });
    log('first tab up');

    await page.keyboard.press(keys.newTab);
    await waitFor('second tab', async () => (await page.getByTestId('tab').count()) === 2);
    await page.keyboard.press(keys.splitRight);
    await waitFor('split pane', async () => (await page.locator('[data-pane-id]').count()) === 2);
    await waitFor('three shells', async () => {
      const s = Object.values(await screens(page));
      return s.length === 3 && s.every((t) => t.trim().length > 0);
    });
    log('second tab split');

    await page.keyboard.type('echo forge-smoke');
    await page.keyboard.press('Enter');
    await waitFor('echo output', async () =>
      Object.values(await screens(page)).some((t) => outputLines(t) >= 1),
    ).catch(async (err) => {
      log(`screens: ${JSON.stringify(await screens(page))}`);
      log(
        `focused: ${await page.evaluate(() => globalThis.document.activeElement?.closest('[data-pane-id]')?.getAttribute('data-pane-id') ?? 'none')}`,
      );
      throw err;
    });
    log('echo rendered');
    if (process.env.FORGE_E2E_SCREENSHOT) {
      // The window renders offscreen (FORGE_E2E=1), so capture from main, not the compositor.
      const png = await app.evaluate(async ({ BrowserWindow }) => {
        const img = await BrowserWindow.getAllWindows()[0].webContents.capturePage();
        return img.toPNG().toString('base64');
      });
      writeFileSync(process.env.FORGE_E2E_SCREENSHOT, Buffer.from(png, 'base64'));
      log(`screenshot ${process.env.FORGE_E2E_SCREENSHOT}`);
    }
    // Let the debounced layout save reach the daemon before quitting.
    await new Promise((r) => setTimeout(r, 800));
    await app.close();
    app = undefined;
    log('app closed; daemon and sessions keep running');

    // Second run: everything comes back.
    ({ app } = await launchApp(runtimeDir));
    page = await app.firstWindow();
    await waitFor('restored tabs', async () => (await page.getByTestId('tab').count()) === 2);
    await waitFor(
      'restored split',
      async () => (await page.locator('[data-pane-id]').count()) === 2,
    );
    await waitFor('replayed output', async () =>
      Object.values(await screens(page)).some((t) => outputLines(t) >= 1),
    );
    const selected = await page.locator('[role=tab][aria-selected=true]').innerText();
    assert(selected.startsWith('2'), `second tab should be active, got "${selected}"`);
    log('layout and session output restored');
  } finally {
    if (app) await app.close().catch((e) => log(`close failed: ${String(e)}`));
    daemon.kill('SIGTERM');
    await new Promise((r) => {
      daemon.once('exit', r);
      setTimeout(r, 3000);
    });
    rmSync(runtimeDir, { recursive: true, force: true });
  }
  log('PASS');
}

if (!reexecUnderXvfb()) {
  if (process.env.FORGE_E2E_XVFB !== '1') {
    log('xvfb-run not found: running with a hidden window (FORGE_E2E=1)');
  }
  main().catch(onFail);
}

function onFail(err) {
  console.error(`[e2e] FAIL: ${err instanceof Error ? (err.stack ?? err.message) : String(err)}`);
  process.exit(1);
}
