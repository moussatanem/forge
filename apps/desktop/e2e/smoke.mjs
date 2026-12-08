// Electron smoke test: real app, real forged, real shell, real git.
//
//   cargo build -p forged -p forge-fake-agent && pnpm --filter @forge/desktop test:e2e
//
// Starts its own forged in a throwaway FORGE_RUNTIME_DIR (the app then finds it through the
// "already running" path). Flow, all in temp directories:
//   1. Shells: second tab, split, `echo forge-smoke`; quit the app, relaunch, layout and output
//      are restored.
//   2. A scratch git repository (isolated git config, one commit) is added as a project (the
//      native folder picker is not available headless, so the e2e hook calls the same
//      controller the "Add project" button uses).
//   3. The composer creates a worktree with the Demo agent (forge-fake-agent, `--speed 0`); the
//      sidebar shows the worktree and the agent; the agent opens as a live tab.
//   4. The Demo agent's permission request is answered from the Inbox slide-over.
//   5. The diff tab lists DEMO.md; a new terminal tab in the worktree runs `pwd`.
//   6. Switch to Shells and back; relaunch the app: the worktree's tabs are restored.
//   7. A `custom` terminal agent (scripted `sh` asking "Proceed? (y/n)") runs in a folder: live
//      terminal, inbox attention item, answered by typing in its terminal.
//   8. The worktree is removed (dirty and busy, so with force); its tabs close.
// No real harness (claude, codex, ...) is ever launched: the daemon's PATH holds only basic
// tools. The daemon is stopped at the end.
//
// The window is never shown on the user's display: on Linux the test re-runs itself under
// `xvfb-run` when available; otherwise (and always) the app runs with FORGE_E2E=1, which keeps
// its window offscreen (never shown) while it still renders for screenshots.
//
// Env: FORGE_DAEMON_BIN (default <repo>/target/debug/forged), FORGE_E2E_SCREENSHOT=<png path>,
// FORGE_E2E_AGENT_SHOTS=<dir> (ws-{sidebar,composer,agent-tab,inbox,diff}.png and
// ws-pty-attention.png), FORGE_E2E_NO_SANDBOX=1 (pass --no-sandbox when AppArmor blocks
// unpackaged Electron), FORGE_E2E_SHELL (default /bin/sh, so the user's shell config cannot
// interfere).
import { spawn, spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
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
  compose: process.platform === 'darwin' ? 'Meta+N' : 'Control+Shift+N',
  diff: process.platform === 'darwin' ? 'Meta+Alt+D' : 'Control+Alt+Shift+D',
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

/**
 * The only programs the daemon finds on its PATH: what forged itself runs (git) and what the
 * e2e shells use. No harness, so detection never finds or probes a real one (claude, codex, ...).
 */
const TOOLS = [
  'sh',
  'git',
  'cat',
  'echo',
  'sleep',
  'env',
  'printf',
  'true',
  'false',
  'ls',
  'pwd',
  'kill',
  'stty',
  'tty',
  'head',
  'tail',
  'wc',
  'sed',
  'grep',
  'tr',
  'mkdir',
  'rm',
  'touch',
  'id',
  'uname',
];

/** Creates `<dir>/bin` with links to TOOLS found on this process's PATH, and returns it. */
function minimalBin(dir) {
  const bin = join(dir, 'bin');
  mkdirSync(bin, { recursive: true });
  const path = (process.env.PATH ?? '').split(delimiter).filter((d) => d !== '');
  for (const tool of TOOLS) {
    const target = path
      .map((d) => join(d, tool))
      .find((p) => {
        try {
          return statSync(p).isFile();
        } catch {
          return false;
        }
      });
    if (target !== undefined) symlinkSync(target, join(bin, tool));
  }
  return bin;
}

function startDaemon(runtimeDir, binDir) {
  return new Promise((resolvePromise, reject) => {
    const child = spawn(daemonBin, [], {
      env: {
        ...process.env,
        // Isolated PATH and harness detection PATH: only TOOLS, never a real harness.
        PATH: binDir,
        FORGE_HARNESS_PATH: binDir,
        FORGE_RUNTIME_DIR: runtimeDir,
        SHELL: process.env.FORGE_E2E_SHELL ?? '/bin/sh',
        FORGE_LOG_STDERR: '0',
        // Scratch repositories never read the user's git config.
        GIT_CONFIG_GLOBAL: '/dev/null',
        GIT_CONFIG_NOSYSTEM: '1',
        // Deterministic Demo agent: no human-pace delays.
        FORGE_FAKE_AGENT_ARGS: '--speed 0',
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

/** Captures the offscreen window from main (FORGE_E2E=1 never maps it on the display). */
async function screenshot(app, file) {
  const png = await app.evaluate(async ({ BrowserWindow }) => {
    const img = await BrowserWindow.getAllWindows()[0].webContents.capturePage();
    return img.toPNG().toString('base64');
  });
  writeFileSync(file, Buffer.from(png, 'base64'));
  log(`screenshot ${file}`);
}

async function inboxCount(page) {
  const t = await page.getByTestId('inbox-button').innerText();
  return Number(t.replace(/\D+/g, '') || '0');
}

function git(cwd, ...args) {
  const r = spawnSync(
    'git',
    ['-c', 'user.name=forge-e2e', '-c', 'user.email=e2e@example.invalid', ...args],
    {
      cwd,
      encoding: 'utf8',
      env: {
        ...process.env,
        GIT_TERMINAL_PROMPT: '0',
        GIT_CONFIG_GLOBAL: '/dev/null',
        GIT_CONFIG_NOSYSTEM: '1',
      },
    },
  );
  if (r.status !== 0) throw new Error(`git ${args.join(' ')} failed: ${r.stderr}`);
  return r.stdout;
}

/** Text of the live terminals shown inside agent panes. */
async function agentScreens(page) {
  return Object.entries(await screens(page))
    .filter(([k]) => k.startsWith('agent:'))
    .map(([, v]) => v);
}

/** The project's non-main worktree rows: `{ path, state }`. */
const linkedWorktrees = (page, mainPath) =>
  page
    .getByTestId('sidebar-worktree')
    .evaluateAll(
      (rows, main) =>
        rows
          .map((r) => ({ path: r.getAttribute('data-path'), state: r.getAttribute('data-state') }))
          .filter((r) => r.path !== main),
      mainPath,
    );

/** Scratch repo: isolated git config, one commit. */
function makeRepo() {
  const dir = mkdtempSync(join(tmpdir(), 'forge-e2e-repo-'));
  git(dir, 'init', '-q', '-b', 'main');
  writeFileSync(join(dir, 'README.md'), '# scratch\n');
  git(dir, 'add', 'README.md');
  git(dir, 'commit', '-q', '-m', 'init');
  return dir;
}

async function addProject(page, dir) {
  const res = await page.evaluate((d) => globalThis.__forgeE2E.addProject(d), dir);
  assert(res.kind === 'added', `project added, got ${JSON.stringify(res)}`);
  await page.getByTestId('sidebar-project').first().waitFor();
  await waitFor(
    'main worktree row',
    async () => (await page.getByTestId('sidebar-worktree').count()) >= 1,
  );
  return res.path;
}

/** Composer: new worktree with the Demo agent. Returns the daemon's worktree path. */
async function createWorktreeAgent(app, page, mainPath, shots) {
  await page.keyboard.press(keys.compose);
  const composer = page.getByTestId('composer');
  await composer.waitFor();
  await composer.locator('[data-run-in=worktree]').waitFor();
  await composer.locator('[data-harness-id=demo] input[type=radio]:checked').waitFor();
  // The daemon's PATH holds no harness: only the Demo agent and `custom` can be picked.
  const pickable = await composer
    .locator('[data-testid=harness]:has(input[type=radio]:not([disabled]))')
    .evaluateAll((rows) => rows.map((r) => r.getAttribute('data-harness-id')).sort());
  assert(
    pickable.includes('demo') && !pickable.includes('claude'),
    `demo pickable and no real harness, got ${JSON.stringify(pickable)}`,
  );
  await composer.locator('#agent-name').fill('e2e-demo');
  await composer.locator('#agent-branch').fill('bad branch');
  await composer.getByTestId('location-error').waitFor();
  await composer.locator('#agent-branch').fill('e2e/demo-worktree');
  await composer.locator('#agent-prompt').fill('demo');
  assert((await composer.getByTestId('location-error').count()) === 0, 'branch accepted');
  if (shots) {
    await composer.evaluate((el) => {
      for (const n of el.querySelectorAll('*')) n.scrollTop = 0;
    });
    await screenshot(app, join(shots, 'ws-composer.png'));
  }
  await composer.getByRole('button', { name: 'Create' }).click();
  await composer.waitFor({ state: 'detached', timeout: 30_000 });
  const wt = await waitFor('ready worktree row', async () => {
    const list = await linkedWorktrees(page, mainPath);
    return list.find((w) => w.state === 'ready') ?? null;
  });
  assert(existsSync(join(wt.path, 'README.md')), 'worktree has the checkout');
  log(`worktree ${wt.path}`);
  return wt.path;
}

async function main() {
  const runtimeDir = mkdtempSync(join(tmpdir(), 'forge-e2e-'));
  const toolsDir = mkdtempSync(join(tmpdir(), 'forge-e2e-tools-'));
  const shots = process.env.FORGE_E2E_AGENT_SHOTS;
  const repoDir = makeRepo();
  const folderDir = mkdtempSync(join(tmpdir(), 'forge-e2e-pty-'));
  log(`runtime dir ${runtimeDir}`);
  const { child: daemon, ready } = await startDaemon(runtimeDir, minimalBin(toolsDir));
  log(`forged ${ready.daemonVersion} pid ${String(ready.pid)}`);
  let app;
  try {
    // ---- Shells: build a layout. ----
    ({ app } = await launchApp(runtimeDir));
    let page = await app.firstWindow();
    await waitFor('first shell prompt', async () => {
      const s = Object.values(await screens(page));
      return s.length === 1 && s[0].trim().length > 0;
    });
    log('first tab up (Shells)');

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
    );
    log('echo rendered');
    if (process.env.FORGE_E2E_SCREENSHOT) await screenshot(app, process.env.FORGE_E2E_SCREENSHOT);

    // ---- Project and worktree with the Demo agent. ----
    const mainPath = await addProject(page, repoDir);
    log(`project added at ${mainPath}`);
    const wtPath = await createWorktreeAgent(app, page, mainPath, shots);

    // Sidebar: worktree row and its agent nested under it.
    const wtRow = page.locator(`[data-testid=sidebar-worktree][data-path="${wtPath}"]`);
    await wtRow.getByTestId('sidebar-agent').waitFor();
    assert(
      (await wtRow.getByTestId('sidebar-agent').innerText()).includes('e2e-demo'),
      'sidebar shows the agent under its worktree',
    );
    // The agent opened as the first tab of the (now active) worktree workspace.
    const pane = page.locator('[data-agent-pane]');
    await pane.waitFor({ timeout: 15_000 });
    await waitFor('worktree workspace shows only its tabs', async () => {
      const tabs = await page.getByTestId('tab').allInnerTexts();
      return tabs.length === 1 && tabs[0].includes('e2e-demo');
    });
    await waitFor('plan', async () => (await pane.getByTestId('plan').count()) > 0, 30_000);
    await waitFor(
      'tool calls',
      async () => (await pane.getByTestId('tool-call').count()) >= 2,
      30_000,
    );
    await waitFor('inbox count 1', async () => (await inboxCount(page)) === 1, 30_000);
    await waitFor(
      'status waitingApproval',
      async () =>
        (await pane.getByTestId('agent-status').getAttribute('data-status')) === 'waitingApproval',
    );
    log('agent tab live: plan, tool calls and approval request');
    if (shots) {
      await screenshot(app, join(shots, 'ws-agent-tab.png'));
      await screenshot(app, join(shots, 'ws-sidebar.png'));
    }

    // ---- Answer from the Inbox slide-over. ----
    await page.getByTestId('inbox-button').click();
    await page.getByTestId('inbox-panel').waitFor();
    const item = page.getByTestId('inbox-item').first();
    await item.waitFor();
    if (shots) await screenshot(app, join(shots, 'ws-inbox.png'));
    await item.locator('[data-decision=allowOnce]').click();
    await waitFor('inbox count 0', async () => (await inboxCount(page)) === 0, 15_000);
    await page.getByTestId('inbox-button').click();
    await page.getByTestId('inbox-panel').waitFor({ state: 'detached' });
    await waitFor(
      'status idle',
      async () => (await pane.getByTestId('agent-status').getAttribute('data-status')) === 'idle',
      30_000,
    );
    assert(existsSync(join(wtPath, 'DEMO.md')), 'DEMO.md written in the worktree');
    log('approved from the inbox; agent idle; DEMO.md written in the worktree');

    // ---- Diff tab. ----
    await page.keyboard.press(keys.diff);
    await waitFor('diff tab', async () => (await page.getByTestId('tab').count()) === 2);
    const file = page.locator('[data-file="DEMO.md"]');
    await file.waitFor({ timeout: 20_000 });
    const header = file.getByRole('button', { name: /DEMO\.md/ });
    if ((await header.getAttribute('aria-expanded')) !== 'true') await header.click();
    await file
      .getByText('This file was written by the Forge Demo agent')
      .waitFor({ timeout: 20_000 });
    if (shots) await screenshot(app, join(shots, 'ws-diff.png'));
    log('diff tab shows DEMO.md');

    // ---- Terminal tab in the worktree. ----
    await page.keyboard.press(keys.newTab);
    await waitFor('terminal tab', async () => (await page.getByTestId('tab').count()) === 3);
    await waitFor('terminal prompt', async () =>
      Object.entries(await screens(page)).some(
        ([k, t]) => !k.startsWith('agent:') && t.trim().length > 0,
      ),
    );
    await page.keyboard.type('pwd');
    await page.keyboard.press('Enter');
    await waitFor('pwd is the worktree', async () =>
      Object.values(await screens(page)).some((t) =>
        t.split('\n').some((l) => l.trim() === wtPath),
      ),
    );
    log('terminal in the worktree: pwd equals the worktree path');

    // ---- Switch to Shells and back. ----
    await page.getByTestId('sidebar-shells').click();
    await waitFor('shells tabs', async () => (await page.getByTestId('tab').count()) === 2);
    await waitFor('shells restored output', async () =>
      Object.values(await screens(page)).some((t) => outputLines(t) >= 1),
    );
    await wtRow.locator('button').first().click();
    await waitFor('worktree tabs back', async () => (await page.getByTestId('tab').count()) === 3);
    await page.getByTestId('sidebar-shells').click();
    await waitFor('shells again', async () => (await page.getByTestId('tab').count()) === 2);
    log('workspace switching keeps each tab tree');

    // Let the debounced layout save reach the daemon before quitting.
    await new Promise((r) => setTimeout(r, 1000));
    await app.close();
    app = undefined;
    log('app closed; daemon and sessions keep running');

    // ---- Relaunch: everything comes back. ----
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
    log('Shells layout and session output restored');

    const wtRow2 = page.locator(`[data-testid=sidebar-worktree][data-path="${wtPath}"]`);
    await wtRow2.waitFor({ timeout: 20_000 });
    await wtRow2.locator('button').first().click();
    await waitFor(
      'worktree tabs restored',
      async () => (await page.getByTestId('tab').count()) === 3,
    );
    const titles = await page.getByTestId('tab').allInnerTexts();
    assert(
      titles.some((t) => t.includes('e2e-demo')) && titles.some((t) => t.includes('Diff')),
      `agent and diff tabs restored, got ${JSON.stringify(titles)}`,
    );
    await page.getByTestId('tab').filter({ hasText: 'e2e-demo' }).click();
    await waitFor(
      'agent pane back',
      async () => (await page.locator('[data-agent-pane]').count()) > 0,
    );
    log('per-worktree tabs restored after relaunch');

    // ---- Terminal agent (custom harness) in a plain folder. ----
    await terminalAgentFlow(app, page, folderDir, shots);

    // ---- Remove the worktree with force. ----
    await wtRow2.locator('button').first().click({ button: 'right' });
    await page.getByTestId('menu-remove').click();
    const confirm = page.getByTestId('confirm-dialog');
    await confirm.waitFor();
    await confirm.getByRole('button', { name: 'Remove anyway' }).click();
    await wtRow2.waitFor({ state: 'detached', timeout: 20_000 });
    assert(!existsSync(wtPath), 'worktree removed from disk');
    assert(
      git(repoDir, 'branch', '--list', 'e2e/demo-worktree').trim() !== '',
      'branch kept after removing the worktree',
    );
    log('worktree removed with force; branch kept');

    // ---- Flight recorder: timeline, rewind, fork, blame, export. ----
    await recorderFlow(app, page, mainPath, repoDir, shots);
  } finally {
    if (app) await app.close().catch((e) => log(`close failed: ${String(e)}`));
    daemon.kill('SIGTERM');
    await new Promise((r) => {
      daemon.once('exit', r);
      setTimeout(r, 3000);
    });
    rmSync(runtimeDir, { recursive: true, force: true });
    rmSync(toolsDir, { recursive: true, force: true });
    rmSync(repoDir, { recursive: true, force: true });
    rmSync(folderDir, { recursive: true, force: true });
  }
  log('PASS');
}

/** Number of `forge-long/<prefix>-NN.txt` files in a worktree. */
function longFiles(wt, prefix) {
  const dir = join(wt, 'forge-long');
  if (!existsSync(dir)) return [];
  return readdirSync(dir).filter((f) => f.startsWith(`${prefix}-`) && f.endsWith('.txt'));
}

/** Waits until the agent pane in view reports `idle`. */
async function waitIdle(page, what) {
  await waitFor(
    `${what} idle`,
    async () =>
      (await page
        .locator('[data-agent-pane]')
        .first()
        .getByTestId('agent-status')
        .getAttribute('data-status')) === 'idle',
    60_000,
  );
}

/**
 * Flight recorder against the real daemon: a Demo agent runs `#long steps=10` in a new worktree;
 * the timeline lists its tool steps, a step's diff previews, the files rewind to step 4, a fork
 * from step 4 (harness demo-alt) gets its own worktree and agent tab, the fork's diff tab blames
 * lines to steps, and the run exports to a file.
 */
async function recorderFlow(app, page, mainPath, repoDir, shots) {
  const known = new Set((await linkedWorktrees(page, mainPath)).map((w) => w.path));
  await page.keyboard.press(keys.compose);
  const composer = page.getByTestId('composer');
  await composer.waitFor();
  await composer.locator('[data-run-in=worktree]').click();
  await composer.locator('[data-harness-id=demo] input[type=radio]').check();
  await composer.locator('#agent-name').fill('e2e-long');
  await composer.locator('#agent-branch').fill('e2e/long-worktree');
  await composer.locator('#agent-prompt').fill('#long steps=10');
  await composer.getByRole('button', { name: 'Create' }).click();
  await composer.waitFor({ state: 'detached', timeout: 30_000 });
  const wt = await waitFor('long worktree row', async () => {
    const list = await linkedWorktrees(page, mainPath);
    return list.find((w) => w.state === 'ready' && !known.has(w.path)) ?? null;
  });
  known.add(wt.path);
  const pane = page.locator('[data-agent-pane]').first();
  await pane.waitFor({ timeout: 15_000 });
  await waitFor('ten long steps', async () => longFiles(wt.path, 'step').length >= 10, 60_000);
  await waitIdle(page, 'long agent');
  log('long agent finished 10 steps');

  // Timeline: at least 10 tool steps.
  const timeline = page.getByTestId('timeline');
  await timeline.waitFor({ timeout: 20_000 });
  // The list is virtualized: count from the header (baseline + prompt + 10 x tool call and
  // message), then filter to tool calls so the first rows are the first tool steps.
  await waitFor(
    'timeline step count',
    async () => Number(/^(\d+) steps/.exec(await timeline.innerText())?.[1] ?? 0) >= 21,
    30_000,
  );
  await timeline.getByTestId('timeline-filter-toolCall').click();
  const toolSteps = timeline.locator('[data-testid=timeline-step]');
  await waitFor('tool steps listed', async () => (await toolSteps.count()) >= 4);
  assert(
    (await toolSteps.nth(3).innerText()).includes('step-04'),
    'fourth tool step writes step-04',
  );
  if (shots) await screenshot(app, join(shots, 'rec-timeline.png'));
  log('timeline lists 10+ tool steps');

  // Step 4: its diff preview is visible.
  await toolSteps.nth(3).click();
  const preview = page.getByTestId('step-preview');
  await preview.waitFor();
  const changed = preview.locator('details summary').filter({ hasText: 'step-04.txt' });
  await changed.first().waitFor({ timeout: 20_000 });
  await changed.first().click();
  await preview.getByText('step 04').first().waitFor({ timeout: 5_000 });
  log('step 4 diff preview visible');

  // Rewind at step 4.
  await page.getByTestId('step-rewind').click();
  await page.getByTestId('rewind-files').waitFor({ timeout: 20_000 });
  if (shots) await screenshot(app, join(shots, 'rec-rewind.png'));
  await page.getByTestId('rewind-confirm').click();
  await page.getByTestId('rewind-done').waitFor({ timeout: 30_000 });
  const left = longFiles(wt.path, 'step');
  assert(left.length === 4, `rewind leaves 4 step files, got ${JSON.stringify(left)}`);
  log('rewind to step 4 restored the files');
  await page
    .getByTestId('rewind-done')
    .locator('xpath=ancestor::*[@role="dialog"]')
    .getByRole('button', { name: 'Close', exact: true })
    .click();
  await page.getByTestId('rewind-done').waitFor({ state: 'detached' });

  // Fork from step 4 with demo-alt.
  await toolSteps.nth(3).click();
  await page.getByTestId('step-preview').getByRole('button', { name: 'Fork' }).click();
  const harnesses = page.getByTestId('fork-harnesses');
  await harnesses.waitFor();
  await harnesses.locator('[data-harness-id=demo-alt] input[type=radio]').check();
  await page.getByPlaceholder('What should the fork do from here?').fill('#long steps=3');
  if (shots) await screenshot(app, join(shots, 'rec-fork.png'));
  await page.getByTestId('fork-submit').click();
  const forkWt = await waitFor(
    'fork worktree row',
    async () => {
      const list = await linkedWorktrees(page, mainPath);
      return list.find((w) => w.state === 'ready' && !known.has(w.path)) ?? null;
    },
    30_000,
  );
  log(`fork worktree ${forkWt.path}`);
  await waitFor(
    'fork agent tab',
    async () => (await page.getByTestId('tab').allInnerTexts()).some((t) => /fork/i.test(t)),
    20_000,
  );
  await waitFor('alt files', async () => longFiles(forkWt.path, 'alt').length >= 3, 60_000);
  const alt = longFiles(forkWt.path, 'alt').sort();
  assert(
    ['alt-05.txt', 'alt-06.txt', 'alt-07.txt'].every((f) => alt.includes(f)),
    `fork wrote alt-05..07, got ${JSON.stringify(alt)}`,
  );
  await waitIdle(page, 'fork agent');
  log('fork agent wrote alt-05..alt-07');

  // Blame in the fork worktree's diff tab.
  await page.keyboard.press(keys.diff);
  await page.getByTestId('blame-toggle').waitFor({ timeout: 20_000 });
  await page.locator('[data-file^="forge-long/"]').first().waitFor({ timeout: 20_000 });
  const blameFile = page.locator('[data-file="forge-long/step-01.txt"]');
  const blameHeader = blameFile.getByRole('button', { name: /step-01\.txt/ });
  if ((await blameHeader.getAttribute('aria-expanded')) !== 'true') await blameHeader.click();
  await blameFile.getByText('step 01').first().waitFor({ timeout: 20_000 });
  await page.getByTestId('blame-toggle').click();
  await page.getByTestId('blame-chip').first().waitFor({ timeout: 30_000 });
  if (shots) await screenshot(app, join(shots, 'rec-blame.png'));
  log('blame chips visible');

  // Export from the fork's agent tab.
  await page.getByTestId('tab').filter({ hasText: /fork/i }).first().click();
  const exportBtn = page.getByTestId('export-run');
  await exportBtn.waitFor();
  await exportBtn.click();
  const anyway = page.getByTestId('export-anyway');
  const status = page.locator('[data-testid=agent-right-panel] [role=status]');
  await waitFor('export result', async () => {
    if ((await anyway.count()) > 0) await anyway.click();
    return (await status.count()) > 0;
  });
  const msg = await status.first().innerText();
  const file = msg.match(/(\/\S+)/)?.[1];
  assert(file !== undefined && existsSync(file), `export file exists, got "${msg}"`);
  log(`run exported to ${file}`);
  void repoDir;
}

/**
 * Terminal agent: `custom` harness running a scripted shell that asks a y/n question, started in
 * a plain folder from the composer. Checks the live terminal, the inbox attention item, answering
 * by typing in the agent terminal, and the end.
 */
async function terminalAgentFlow(app, page, folder, shots) {
  await page.keyboard.press(keys.compose);
  const composer = page.getByTestId('composer');
  await composer.waitFor();
  await composer.locator('[data-run-in=folder]').click();
  await composer.locator('#composer-folder').fill(folder);
  await composer.locator('[data-harness-id=custom] input[type=radio]').check();
  await composer
    .locator('#agent-command')
    .fill(`sh -c 'echo ready; read -p "Proceed? (y/n) " a; echo got $a; sleep 1'`);
  const argv = composer.getByTestId('argv-item');
  await waitFor('argv preview', async () => (await argv.count()) === 3);
  assert((await argv.nth(0).innerText()) === 'sh', 'argv[0] is sh');
  await composer.locator('#agent-name').fill('e2e-pty');
  await composer.locator('#agent-prompt').fill('');
  await composer.getByRole('button', { name: 'Start' }).click();

  const pane = page.locator('[data-agent-pane][data-view=terminal]');
  await pane.waitFor({ timeout: 15_000 });
  await pane.getByTestId('agent-terminal').waitFor();
  await waitFor(
    'agent terminal shows ready',
    async () =>
      (await agentScreens(page)).some((t) => t.split('\n').some((l) => l.trim() === 'ready')),
    20_000,
  );
  log('terminal agent started; live terminal shows its output');

  await waitFor('attention item', async () => (await inboxCount(page)) === 1, 20_000);
  await page.getByTestId('inbox-button').click();
  const item = page.getByTestId('inbox-item').first();
  await item.waitFor();
  const excerpt = await item.getByTestId('inbox-excerpt').innerText();
  assert(excerpt.includes('Proceed? (y/n)'), `excerpt shows the question, got ${excerpt}`);
  assert((await item.locator('[data-decision]').count()) === 0, 'attention has no decisions');
  if (shots) await screenshot(app, join(shots, 'ws-pty-attention.png'));
  await item.getByTestId('inbox-go-to-agent').click();
  await pane.waitFor();
  // Go to agent focuses the agent's terminal: typing answers the question there.
  await waitFor('agent terminal focused', () =>
    page.evaluate(
      () =>
        (globalThis.document.activeElement?.closest('[data-testid=agent-terminal]') ?? null) !==
        null,
    ),
  );
  await page.keyboard.type('y');
  await page.keyboard.press('Enter');
  await waitFor('attention cleared', async () => (await inboxCount(page)) === 0, 15_000);
  await waitFor(
    'agent terminal shows the answer',
    async () => (await agentScreens(page)).some((t) => t.includes('got y')),
    15_000,
  );
  await waitFor(
    'terminal agent done',
    async () => (await pane.getByTestId('agent-status').getAttribute('data-status')) === 'done',
    20_000,
  );
  log('answered in the agent terminal; agent ended');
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
