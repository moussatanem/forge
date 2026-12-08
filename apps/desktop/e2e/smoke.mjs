// Electron smoke test: real app, real forged, real shell.
//
//   cargo build -p forged && pnpm --filter @forge/desktop test:e2e
//
// Starts its own forged in a throwaway FORGE_RUNTIME_DIR (the app then finds it through the
// "already running" path), opens a second tab and a split, runs `echo forge-smoke`, quits the
// app, relaunches it and checks the layout and the session's output were restored. Then it
// starts the Demo agent (forge-fake-agent, `--speed 0`) in a fresh scratch folder from the New
// agent dialog, checks its plan, tool calls and DEMO.md diff, approves its request from the
// inbox and waits for it to go idle. Then it runs a `custom` terminal agent (a scripted `sh`
// asking "Proceed? (y/n)"), checks its live terminal, the inbox attention item and its excerpt,
// answers by typing in the agent's terminal and waits for it to end. Last, it runs a Demo agent
// in a new worktree of a scratch git repository, checks the worktree badge and removes the agent
// with its worktree. No real harness (claude, codex, ...) is ever launched. The daemon is
// stopped at the end.
//
// The window is never shown on the user's display: on Linux the test re-runs itself under
// `xvfb-run` when available; otherwise (and always) the app runs with FORGE_E2E=1, which keeps
// its window offscreen (never shown) while it still renders for screenshots.
//
// Build first: cargo build -p forged -p forge-fake-agent
//
// Env: FORGE_DAEMON_BIN (default <repo>/target/debug/forged), FORGE_E2E_SCREENSHOT=<png path>,
// FORGE_E2E_AGENT_SHOTS=<dir> (agents-{agents,detail,inbox}.png from the Demo agent flow,
// agents2-{pty,attention,new-worktree}.png from the terminal agent and worktree flows),
// FORGE_E2E_NO_SANDBOX=1 (pass --no-sandbox when AppArmor blocks unpackaged Electron),
// FORGE_E2E_SHELL (default /bin/sh, so the user's shell config cannot interfere).
import { spawn, spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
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

async function badge(page) {
  const b = page.getByTestId('inbox-badge');
  return (await b.count()) === 0 ? 0 : Number(await b.innerText());
}

/** Demo agent: create, watch the transcript, approve from the inbox, see it go idle. */
async function demoAgentFlow(app, page) {
  const shots = process.env.FORGE_E2E_AGENT_SHOTS;
  await page.getByTestId('activity-agents').click();
  await page.getByTestId('control-room').waitFor();
  await page.getByTestId('new-agent').click();
  const dialog = page.getByTestId('new-agent-dialog');
  await dialog.waitFor();
  await dialog.locator('[data-harness-id=demo] input[type=radio]:checked').waitFor();
  // The daemon's PATH holds no harness: only the Demo agent and `custom` can be picked.
  const pickable = await dialog
    .locator('[data-testid=harness]:has(input[type=radio]:not([disabled]))')
    .evaluateAll((rows) => rows.map((r) => r.getAttribute('data-harness-id')).sort());
  assert(
    JSON.stringify(pickable) === JSON.stringify(['custom', 'demo']),
    `only demo and custom are available, got ${JSON.stringify(pickable)}`,
  );
  // The dialog defaults the Demo agent to a fresh scratch folder made by main.
  const dirInput = dialog.locator('#agent-dir');
  const scratch = await waitFor(
    'scratch folder',
    async () => (await dirInput.inputValue()) || null,
  );
  assert(scratch.includes('forge-demo-'), `unexpected default folder ${scratch}`);
  assert((await dialog.locator('#agent-prompt').inputValue()) === 'demo', 'prompt prefilled');
  try {
    await dialog.getByRole('button', { name: 'Start agent' }).click();
    const pane = page.locator('[data-agent-pane]');
    await pane.waitFor({ timeout: 15_000 });
    log(`demo agent started in ${scratch}`);

    await waitFor('plan', async () => (await pane.getByTestId('plan').count()) > 0, 30_000);
    await waitFor(
      'tool calls',
      async () => (await pane.getByTestId('tool-call').count()) >= 2,
      30_000,
    );
    await waitFor(
      'DEMO.md diff',
      async () =>
        (await pane.getByTestId('diff').filter({ hasText: 'DEMO.md' }).count()) > 0 &&
        (await pane.locator('[data-diff=add]').count()) > 0,
      30_000,
    );
    await waitFor('inbox badge 1', async () => (await badge(page)) === 1, 30_000);
    await waitFor(
      'status waitingApproval',
      async () =>
        (await pane.getByTestId('agent-status').getAttribute('data-status')) === 'waitingApproval',
    );
    log('plan, tool calls, diff and approval request shown');
    if (shots) await screenshot(app, join(shots, 'agents-detail.png'));

    await page.getByTestId('activity-agents').click();
    await page.getByTestId('agent-card').first().waitFor();
    if (shots) await screenshot(app, join(shots, 'agents-agents.png'));

    await page.getByTestId('activity-inbox').click();
    const item = page.getByTestId('inbox-item').first();
    await item.waitFor();
    if (shots) await screenshot(app, join(shots, 'agents-inbox.png'));
    await item.locator('[data-decision=allowOnce]').click();
    await waitFor('inbox badge 0', async () => (await badge(page)) === 0, 15_000);
    log('approved from the inbox');

    await page.getByTestId('activity-agents').click();
    await waitFor(
      'status idle',
      async () =>
        (await page
          .getByTestId('agent-card')
          .first()
          .getByTestId('agent-status')
          .getAttribute('data-status')) === 'idle',
      30_000,
    );
    assert(existsSync(join(scratch, 'DEMO.md')), 'DEMO.md written in the scratch folder');
    log('demo agent idle; DEMO.md written');
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

/** Text of the live terminals shown inside agent panes. */
async function agentScreens(page) {
  return Object.entries(await screens(page))
    .filter(([k]) => k.startsWith('agent:'))
    .map(([, v]) => v);
}

async function openNewAgentDialog(page) {
  await page.getByTestId('activity-agents').click();
  await page.getByTestId('control-room').waitFor();
  await page.getByTestId('new-agent').click();
  const dialog = page.getByTestId('new-agent-dialog');
  await dialog.waitFor();
  // Harness detection done: the default (Demo agent) is selected.
  await dialog.locator('[data-harness-id=demo] input[type=radio]:checked').waitFor();
  return dialog;
}

/**
 * Terminal agent: `custom` harness running a scripted shell that asks a y/n question. Checks the
 * live terminal, the inbox attention item, answering by typing in the agent terminal, and the end.
 */
async function terminalAgentFlow(app, page) {
  const shots = process.env.FORGE_E2E_AGENT_SHOTS;
  const scratch = mkdtempSync(join(tmpdir(), 'forge-e2e-pty-'));
  try {
    const dialog = await openNewAgentDialog(page);
    await dialog.locator('[data-harness-id=custom] input[type=radio]').check();
    await dialog
      .locator('#agent-command')
      .fill(`sh -c 'echo ready; read -p "Proceed? (y/n) " a; echo got $a; sleep 1'`);
    const argv = dialog.getByTestId('argv-item');
    await waitFor('argv preview', async () => (await argv.count()) === 3);
    assert((await argv.nth(0).innerText()) === 'sh', 'argv[0] is sh');
    await dialog.locator('#agent-dir').fill(scratch);
    await dialog.locator('#agent-name').fill('e2e-pty');
    await dialog.locator('#agent-prompt').fill('');
    await dialog.getByRole('button', { name: 'Start agent' }).click();

    const pane = page.locator('[data-agent-pane][data-view=terminal]');
    await pane.waitFor({ timeout: 15_000 });
    await pane.getByTestId('agent-terminal').waitFor();
    await pane.getByTestId('status-estimated').waitFor();
    await waitFor(
      'agent terminal shows ready',
      async () =>
        (await agentScreens(page)).some((t) => t.split('\n').some((l) => l.trim() === 'ready')),
      20_000,
    );
    log('terminal agent started; live terminal shows its output');

    await waitFor('attention item', async () => (await badge(page)) === 1, 20_000);
    if (shots) await screenshot(app, join(shots, 'agents2-pty.png'));
    await page.getByTestId('activity-inbox').click();
    const item = page.getByTestId('inbox-item').first();
    await item.waitFor();
    const excerpt = await item.getByTestId('inbox-excerpt').innerText();
    assert(excerpt.includes('Proceed? (y/n)'), `excerpt shows the question, got ${excerpt}`);
    assert((await item.locator('[data-decision]').count()) === 0, 'attention has no decisions');
    if (shots) await screenshot(app, join(shots, 'agents2-attention.png'));
    log('inbox attention item with excerpt');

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
    await waitFor('attention cleared', async () => (await badge(page)) === 0, 15_000);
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
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

function git(cwd, ...args) {
  const r = spawnSync(
    'git',
    ['-c', 'user.name=forge-e2e', '-c', 'user.email=e2e@example.invalid', ...args],
    { cwd, encoding: 'utf8', env: { ...process.env, GIT_TERMINAL_PROMPT: '0' } },
  );
  if (r.status !== 0) throw new Error(`git ${args.join(' ')} failed: ${r.stderr}`);
  return r.stdout;
}

/** Demo agent in a new worktree of a scratch repository; then removed along with the worktree. */
async function worktreeFlow(app, page) {
  const shots = process.env.FORGE_E2E_AGENT_SHOTS;
  const repoDir = mkdtempSync(join(tmpdir(), 'forge-e2e-repo-'));
  const branch = 'e2e/demo-worktree';
  try {
    git(repoDir, 'init', '-q');
    writeFileSync(join(repoDir, 'README.md'), '# scratch\n');
    git(repoDir, 'add', 'README.md');
    git(repoDir, 'commit', '-q', '-m', 'init');

    const dialog = await openNewAgentDialog(page);
    await dialog.locator('[data-run-in=worktree]').click();
    await dialog.locator('#agent-dir').fill(repoDir);
    await dialog.locator('#agent-branch').fill('bad branch');
    await dialog.getByTestId('location-error').waitFor();
    await dialog.locator('#agent-branch').fill(branch);
    await dialog.locator('#agent-name').fill('e2e-worktree');
    // No prompt: the agent stays idle and its worktree clean.
    await dialog.locator('#agent-prompt').fill('');
    assert((await dialog.getByTestId('location-error').count()) === 0, 'branch accepted');
    if (shots) await screenshot(app, join(shots, 'agents2-new-worktree.png'));
    await dialog.getByRole('button', { name: 'Start agent' }).click();
    await page.locator('[data-agent-pane]').first().waitFor({ timeout: 15_000 });

    await page.getByTestId('activity-agents').click();
    const card = page.getByTestId('agent-card').filter({ hasText: 'e2e-worktree' });
    await card.waitFor();
    const wtBadge = card.getByTestId('worktree-badge');
    await wtBadge.waitFor();
    assert((await wtBadge.innerText()).trim() === branch, 'worktree badge shows the branch');
    const wtPath = await wtBadge.getAttribute('data-worktree-path');
    assert(wtPath !== null && existsSync(wtPath), `worktree exists at ${String(wtPath)}`);
    assert(existsSync(join(wtPath, 'README.md')), 'worktree has the checkout');
    log(`demo agent in worktree ${wtPath}`);
    await waitFor(
      'worktree agent idle',
      async () => (await card.getByTestId('agent-status').getAttribute('data-status')) === 'idle',
      20_000,
    );

    await card.getByTestId('agent-remove').click();
    const remove = page.getByTestId('remove-agent-dialog');
    await remove.waitFor();
    await remove.getByTestId('remove-worktree').check();
    await remove.getByTestId('remove-confirm').click();
    await waitFor('card removed', async () => (await card.count()) === 0, 15_000);
    assert(!existsSync(wtPath), 'worktree removed');
    assert(git(repoDir, 'branch', '--list', branch).trim() !== '', 'branch kept');
    log('agent and its clean worktree removed; branch kept');
  } finally {
    rmSync(repoDir, { recursive: true, force: true });
  }
}

async function main() {
  const runtimeDir = mkdtempSync(join(tmpdir(), 'forge-e2e-'));
  const toolsDir = mkdtempSync(join(tmpdir(), 'forge-e2e-tools-'));
  log(`runtime dir ${runtimeDir}`);
  const { child: daemon, ready } = await startDaemon(runtimeDir, minimalBin(toolsDir));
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
    if (process.env.FORGE_E2E_SCREENSHOT) await screenshot(app, process.env.FORGE_E2E_SCREENSHOT);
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

    await demoAgentFlow(app, page);
    await terminalAgentFlow(app, page);
    await worktreeFlow(app, page);
  } finally {
    if (app) await app.close().catch((e) => log(`close failed: ${String(e)}`));
    daemon.kill('SIGTERM');
    await new Promise((r) => {
      daemon.once('exit', r);
      setTimeout(r, 3000);
    });
    rmSync(runtimeDir, { recursive: true, force: true });
    rmSync(toolsDir, { recursive: true, force: true });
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
