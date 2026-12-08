// Spike A: scripted runner for the renderer benchmark (dev-only, not shipped).
//
//   pnpm --filter @forge/desktop bench -- [--targets=a,b] [--renderers=webgl,dom]
//                                          [--mb=32] [--reps=3] [--samples=1000] [--no-build]
//                                          [--window=1200x820] [--attempts=3]
//                                          [--headless-compositor]
//   pnpm --filter @forge/desktop bench -- --summarize=bench/results/<timestamp>
//
// --summarize=<dir>: only rebuild <dir>/summary.md from the <target>-<renderer>.json files in
// it (summary.md is written at the end of a run, so an interrupted run has none). If
// summary.md already exists it is kept and summary.rebuilt.md is written instead.
//
// --headless-compositor (Linux): run every target inside a private, headless GNOME Shell
// (mutter) with a virtual monitor and its own Xwayland, so no window appears on the user's
// desktop. Rendering still uses the real GPU (EGL on the DRM render node); only presentation
// goes to a virtual monitor. See startHeadlessCompositor() and docs/spikes/spike-a-renderer.md.
//
// Targets:
//   electron            Electron, default ozone platform (macOS, or Linux auto-detect)
//   electron-wayland    Electron with --ozone-platform=wayland (Linux, needs WAYLAND_DISPLAY)
//   electron-x11        Electron with --ozone-platform=x11 (Linux, needs DISPLAY / XWayland)
//   webkit              Playwright WebKit, headed. Linux: WebKitGTK (GTK4 MiniBrowser), a proxy
//                       for Tauri's webkit2gtk-4.1. macOS: WebKit, a proxy for WKWebView.
//   webkit-wayland      Same, forcing GDK_BACKEND=wayland (Linux)
//   webkit-x11          Same, forcing GDK_BACKEND=x11 (Linux)
//   chromium            Playwright Chromium, headed (engine baseline without Electron)
//   chrome[-wayland|-x11]  Installed Google Chrome (channel 'chrome'), headed, OS sandbox on.
//                       Same Blink/Viz/ANGLE stack as Electron; useful when Electron cannot start.
//
// Playwright browsers are downloaded to the user cache, no sudo:
//   pnpm --filter @forge/desktop exec playwright-core install webkit chromium
// If WebKit lacks host libraries and you cannot install them system-wide, extract the .debs
// (apt-get download + dpkg-deb -x) somewhere and launch through a small wrapper script that
// extends LD_LIBRARY_PATH: FORGE_BENCH_WEBKIT_EXECUTABLE=/path/to/wrapper.sh (see spike doc).
//
// Results: bench/results/<timestamp>/<target>-<renderer>.json and summary.md (gitignored).
import { execFileSync, spawn } from 'node:child_process';
import {
  chmodSync,
  createReadStream,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { arch, cpus, platform, release, tmpdir } from 'node:os';
import { dirname, extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';
import { TABLE_HEADER, summarizeDir, summaryRow } from './summary.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);

function parseArgs(argv) {
  const args = {};
  for (const a of argv) {
    const m = /^--([^=]+)(?:=(.*))?$/.exec(a);
    if (m) {
      args[m[1]] = m[2] ?? true;
    }
  }
  return args;
}

const args = parseArgs(process.argv.slice(2));
const isLinux = platform() === 'linux';
const headless = args['headless-compositor'] === true;
// --summarize launches nothing, so the compositor flag is irrelevant there.
if (headless && !isLinux && typeof args.summarize !== 'string') {
  throw new Error('--headless-compositor is Linux-only');
}
const defaultTargets = isLinux
  ? [
      headless || process.env.WAYLAND_DISPLAY ? 'electron-wayland' : null,
      headless || process.env.DISPLAY ? 'electron-x11' : null,
      headless || process.env.WAYLAND_DISPLAY ? 'webkit-wayland' : null,
      headless || process.env.DISPLAY ? 'webkit-x11' : null,
    ].filter(Boolean)
  : ['electron', 'webkit'];

/** Environment for every browser we launch; replaced by startHeadlessCompositor(). */
let childEnv = { ...process.env };
/** Describes where windows are shown, recorded in every report. */
let displayInfo = { kind: 'user-session', sessionType: process.env.XDG_SESSION_TYPE ?? null };
const targets = typeof args.targets === 'string' ? args.targets.split(',') : defaultTargets;
const renderers = typeof args.renderers === 'string' ? args.renderers.split(',') : ['webgl', 'dom'];
const query = new URLSearchParams();
for (const k of ['mb', 'reps', 'samples', 'scrollback', 'chunkKb']) {
  if (typeof args[k] === 'string') {
    query.set(k, args[k]);
  }
}

const windowArg = typeof args.window === 'string' ? args.window : '1200x820';
const windowMatch = /^(\d+)x(\d+)$/.exec(windowArg);
if (!windowMatch) {
  throw new Error(`--window must look like 1200x820, got ${windowArg}`);
}
const windowSize = { width: Number(windowMatch[1]), height: Number(windowMatch[2]) };

const attempts = Math.max(1, Number(args.attempts ?? 3) || 3);

/** Gets or sets an org.gnome.Shell D-Bus property on the private bus. */
function gdbusShell(env, op, prop, value) {
  const argv = ['call', '--session', '--dest', 'org.gnome.Shell', '--object-path'];
  argv.push('/org/gnome/Shell', '--method', `org.freedesktop.DBus.Properties.${op}`);
  argv.push('org.gnome.Shell', prop, ...(value === undefined ? [] : [value]));
  return execFileSync('gdbus', argv, {
    env,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  });
}

/** Called before each attempt; a no-op unless the headless compositor is running. */
let ensureNoOverview = async () => undefined;

async function waitFor(check, timeoutMs, what) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const v = check();
    if (v) return v;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 200));
  }
}

/**
 * Starts a private headless GNOME Shell (mutter) on a virtual monitor, with its own D-Bus
 * session bus, XDG dirs and runtime dir under the system temp dir, so neither the user's
 * desktop nor their settings are touched. Mutter renders with EGL on the DRM render node, so
 * WebGL/compositing stay GPU-backed (unlike Xvfb + llvmpipe). Returns a stop() function.
 *
 * X11: mutter's own on-demand Xwayland cannot start here (it asks systemd, which the private
 * bus does not have, and X clients then hang), so the shell runs with --no-x11 and a rootful
 * Xwayland (glamor, GPU-backed) runs as a Wayland client of it, serving the *-x11 targets.
 * There is no X window manager inside it: fine for a single bench window.
 */
async function startHeadlessCompositor() {
  const root = mkdtempSync(join(tmpdir(), 'forge-hc-'));
  const runtime = join(root, 'runtime');
  for (const d of ['runtime', 'config', 'data', 'cache', 'state']) {
    mkdirSync(join(root, d), { recursive: true });
  }
  chmodSync(root, 0o700);
  chmodSync(runtime, 0o700);
  const socket = 'forge-bench-0';
  const monitor =
    typeof args['virtual-monitor'] === 'string' ? args['virtual-monitor'] : '1920x1080@60';
  const busFile = join(root, 'bus-address');
  const logFile = join(root, 'gnome-shell.log');
  // Settings go to the private dconf DB (XDG_CONFIG_HOME): no idle blanking/lock (a blanked
  // virtual monitor stops frame callbacks), no welcome tour dialog covering the window.
  const script = [
    `printf %s "$DBUS_SESSION_BUS_ADDRESS" > '${busFile}'`,
    'gsettings set org.gnome.desktop.session idle-delay 0',
    'gsettings set org.gnome.desktop.screensaver idle-activation-enabled false',
    'gsettings set org.gnome.desktop.screensaver lock-enabled false',
    "gsettings set org.gnome.shell welcome-dialog-last-shown-version '999'",
    `exec gnome-shell --headless --wayland --no-x11 --virtual-monitor ${monitor} --wayland-display ${socket} > '${logFile}' 2>&1`,
  ].join('; ');
  const env = {
    HOME: process.env.HOME ?? '',
    PATH: process.env.PATH ?? '/usr/bin:/bin',
    USER: process.env.USER ?? '',
    LANG: process.env.LANG ?? 'C.UTF-8',
    XDG_RUNTIME_DIR: runtime,
    XDG_CONFIG_HOME: join(root, 'config'),
    XDG_DATA_HOME: join(root, 'data'),
    XDG_CACHE_HOME: join(root, 'cache'),
    XDG_STATE_HOME: join(root, 'state'),
  };
  const child = spawn('dbus-run-session', ['--', 'sh', '-c', script], {
    env,
    detached: true,
    stdio: 'ignore',
  });
  let xwayland = null;
  let stopped = false;
  const stop = () => {
    if (stopped) return;
    stopped = true;
    xwayland?.kill('SIGTERM');
    const alive = () => {
      try {
        process.kill(-child.pid, 0);
        return true;
      } catch {
        return false;
      }
    };
    if (alive()) process.kill(-child.pid, 'SIGTERM');
    // Synchronous on purpose (also runs from the 'exit' handler): give the session's services
    // up to 5 s to exit so they stop writing into the temp dir before it is removed.
    for (let i = 0; i < 50 && alive(); i++) execFileSync('sleep', ['0.1']);
    if (alive()) process.kill(-child.pid, 'SIGKILL');
    try {
      rmSync(root, { recursive: true, force: true, maxRetries: 5 });
    } catch (e) {
      console.error(`[bench] could not remove ${root}: ${String(e?.message ?? e)}`);
    }
  };
  process.on('exit', stop);
  try {
    await waitFor(() => existsSync(join(runtime, socket)), 30000, 'the headless Wayland socket');
    const bus = readFileSync(busFile, 'utf8').trim();
    // GNOME Shell opens the overview once its startup animation is done; app windows behind
    // the overview get no frame callbacks, so requestAnimationFrame stalls. Wait for startup,
    // then close it (and re-check before every attempt, see ensureNoOverview()).
    await waitFor(
      () => existsSync(logFile) && readFileSync(logFile, 'utf8').includes('GNOME Shell started'),
      30000,
      'GNOME Shell startup',
    );
    const shellEnv = { ...env, DBUS_SESSION_BUS_ADDRESS: bus };
    ensureNoOverview = async () => {
      await waitFor(
        () => {
          try {
            gdbusShell(shellEnv, 'Set', 'OverviewActive', '<false>');
            return gdbusShell(shellEnv, 'Get', 'OverviewActive').includes('false');
          } catch {
            return false;
          }
        },
        20000,
        'the GNOME Shell overview to close',
      );
    };
    await new Promise((r) => setTimeout(r, 2000));
    await ensureNoOverview();

    const [w, h] = monitor.split('@')[0].split('x');
    const xauthFile = join(root, 'Xauthority');
    const cookie = execFileSync('mcookie', { encoding: 'utf8' }).trim();
    // The server accepts every cookie in its -auth file; the client entry is added below once
    // the display number is known.
    execFileSync('xauth', ['-q', '-f', xauthFile, 'add', ':0', '.', cookie]);
    xwayland = spawn(
      'Xwayland',
      ['-displayfd', '1', '-geometry', `${w}x${h}`, '-nolisten', 'tcp', '-auth', xauthFile],
      { env: { ...env, WAYLAND_DISPLAY: socket }, stdio: ['ignore', 'pipe', 'ignore'] },
    );
    let xOut = '';
    xwayland.stdout.on('data', (d) => {
      xOut += String(d);
    });
    const xNum = await waitFor(() => /^(\d+)\n/.exec(xOut)?.[1], 15000, 'Xwayland');
    const xDisplay = `:${xNum}`;
    execFileSync('xauth', ['-q', '-f', xauthFile, 'add', xDisplay, '.', cookie]);
    // Only the nested compositor is reachable from the browsers: the user's display sockets,
    // session bus and runtime dir are dropped from the child environment.
    const dropped = new Set([
      'DISPLAY',
      'WAYLAND_DISPLAY',
      'XAUTHORITY',
      'DBUS_SESSION_BUS_ADDRESS',
    ]);
    childEnv = Object.fromEntries(Object.entries(process.env).filter(([k]) => !dropped.has(k)));
    Object.assign(childEnv, {
      XDG_RUNTIME_DIR: runtime,
      WAYLAND_DISPLAY: socket,
      DISPLAY: xDisplay,
      XAUTHORITY: xauthFile,
      DBUS_SESSION_BUS_ADDRESS: bus,
      XDG_SESSION_TYPE: 'wayland',
    });
    displayInfo = {
      kind: 'headless-gnome-shell',
      gnomeShell: execFileSync('gnome-shell', ['--version'], { encoding: 'utf8' }).trim(),
      virtualMonitor: monitor,
      wayland: socket,
      x11: `${xDisplay} (rootful Xwayland ${w}x${h}, no window manager)`,
    };
    console.log(`[bench] headless compositor up: wayland=${socket} x11=${xDisplay} (${monitor})`);
    return stop;
  } catch (e) {
    const tail = existsSync(logFile) ? readFileSync(logFile, 'utf8').slice(-2000) : '';
    stop();
    throw new Error(`${String(e?.message ?? e)}\n${tail}`, { cause: e });
  }
}

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json',
};

function serve(root) {
  const server = createServer((req, res) => {
    const pathname = new URL(req.url ?? '/', 'http://localhost').pathname;
    let decoded;
    try {
      decoded = decodeURIComponent(pathname);
    } catch {
      res.writeHead(400).end();
      return;
    }
    const rel = normalize(decoded).replace(/^([/\\])+/, '');
    const file = join(root, rel === '' ? 'index.html' : rel);
    if (!file.startsWith(root) || !existsSync(file) || !statSync(file).isFile()) {
      res.writeHead(404).end();
      return;
    }
    res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
    createReadStream(file).pipe(res);
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      resolve({ server, base: `http://127.0.0.1:${String(addr.port)}/` });
    });
  });
}

/** Sum RSS (MB) of a process and all its descendants. Works on Linux and macOS. */
function treeRssMb(rootPid) {
  try {
    const out = execFileSync('ps', ['-A', '-o', 'pid=,ppid=,rss='], { encoding: 'utf8' });
    const rows = out
      .trim()
      .split('\n')
      .map((l) => l.trim().split(/\s+/).map(Number));
    const kids = new Map();
    for (const [pid, ppid] of rows) {
      if (!kids.has(ppid)) kids.set(ppid, []);
      kids.get(ppid).push(pid);
    }
    const rss = new Map(rows.map(([pid, , r]) => [pid, r]));
    let total = 0;
    const stack = [rootPid];
    while (stack.length > 0) {
      const p = stack.pop();
      total += rss.get(p) ?? 0;
      stack.push(...(kids.get(p) ?? []));
    }
    return total / 1024;
  } catch {
    return null;
  }
}

/**
 * On Ubuntu >= 23.10, AppArmor restricts unprivileged user namespaces, so an unpackaged
 * Electron (chrome-sandbox not setuid root) aborts at startup. The runner never disables the
 * OS sandbox on its own: either make the helper setuid root (see docs/spikes/spike-a-renderer.md)
 * or explicitly opt in with FORGE_BENCH_NO_SANDBOX=1 for a throwaway bench run.
 */
function sandboxHint(electronBin) {
  if (!isLinux) return '';
  try {
    const restricted =
      readFileSync('/proc/sys/kernel/apparmor_restrict_unprivileged_userns', 'utf8').trim() === '1';
    const helper = statSync(join(dirname(electronBin), 'chrome-sandbox'));
    const setuidRoot = helper.uid === 0 && (helper.mode & 0o4000) !== 0;
    return restricted && !setuidRoot
      ? ' (AppArmor blocks the Chromium sandbox for unpackaged Electron; see spike doc)'
      : '';
  } catch {
    return '';
  }
}

function runElectron(url, outFile, ozone) {
  const electronBin = require('electron');
  const argv = [];
  const noSandbox = process.env.FORGE_BENCH_NO_SANDBOX === '1';
  if (noSandbox) argv.push('--no-sandbox');
  if (ozone) argv.push(`--ozone-platform=${ozone}`);
  argv.push(join(here, 'electron-main.mjs'));
  return new Promise((resolve, reject) => {
    const child = spawn(electronBin, argv, {
      stdio: ['ignore', 'inherit', 'inherit'],
      env: {
        ...childEnv,
        FORGE_BENCH_URL: url,
        FORGE_BENCH_OUT: outFile,
        FORGE_BENCH_OS_SANDBOX: noSandbox ? 'disabled-by-user' : 'enabled',
        // A stall can block the renderer main thread (sync GL call waiting on a swap that the
        // compositor never completes for an occluded window), so the in-page watchdog cannot
        // fire: bound each attempt from the main process too.
        FORGE_BENCH_TIMEOUT_MS: process.env.FORGE_BENCH_TIMEOUT_MS ?? '300000',
        FORGE_BENCH_WINDOW: `${String(windowSize.width)}x${String(windowSize.height)}`,
      },
    });
    child.on('error', reject);
    child.on('exit', (code) => {
      if (code === 0) {
        // A missing or truncated report must reject (and so be retried), not throw here.
        try {
          resolve(JSON.parse(readFileSync(outFile, 'utf8')));
        } catch (e) {
          reject(new Error(`electron exited 0 but its report is unreadable: ${String(e)}`));
        }
      } else {
        reject(
          new Error(
            `electron exited with ${String(code)}${noSandbox ? '' : sandboxHint(electronBin)}`,
          ),
        );
      }
    });
  });
}

async function runPlaywright(engine, url, outFile, gdkBackend, opts = {}) {
  const pw = await import('playwright-core');
  const type = engine === 'webkit' ? pw.webkit : pw.chromium;
  const env = { ...childEnv };
  if (gdkBackend) env.GDK_BACKEND = gdkBackend;
  const launchArgs = engine === 'chromium' ? ['--js-flags=--expose-gc'] : [];
  if (opts.ozone) launchArgs.push(`--ozone-platform=${opts.ozone}`);
  const server = await type.launchServer({
    headless: false,
    env,
    args: launchArgs,
    ...(engine === 'webkit' && process.env.FORGE_BENCH_WEBKIT_EXECUTABLE
      ? { executablePath: process.env.FORGE_BENCH_WEBKIT_EXECUTABLE }
      : {}),
    // Never silently drop Chromium's OS sandbox (Playwright's default is to disable it).
    ...(engine === 'chromium' ? { chromiumSandbox: true } : {}),
    ...(opts.channel ? { channel: opts.channel } : {}),
  });
  const pid = server.process().pid;
  const browser = await type.connect(server.wsEndpoint());
  try {
    const page = await browser.newPage({ viewport: windowSize });
    await page.goto(url);
    await page.bringToFront();
    await page.waitForTimeout(1500);
    const baselineTotalMb = treeRssMb(pid);
    const result = await page.evaluate(() => globalThis.forgeBench.run());
    const afterTotalMb = treeRssMb(pid);
    const report = {
      harness: {
        engine,
        browserVersion: browser.version(),
        platform: process.platform,
        arch: process.arch,
        gdkBackend: gdkBackend ?? null,
        channel: opts.channel ?? null,
        ozonePlatform: opts.ozone ?? null,
        sessionType: childEnv.XDG_SESSION_TYPE ?? null,
        display: displayInfo,
        note:
          engine === 'webkit' && isLinux
            ? 'Playwright WebKitGTK (GTK4 MiniBrowser) used as a proxy for Tauri webkit2gtk-4.1'
            : null,
      },
      processMemory: { baselineTotalMb, afterTotalMb, method: 'ps RSS of browser process tree' },
      result,
    };
    writeFileSync(outFile, JSON.stringify(report, null, 2));
    return report;
  } finally {
    await browser.close().catch(() => undefined);
    await server.close().catch(() => undefined);
  }
}

function runTarget(target, url, outFile) {
  switch (target) {
    case 'electron':
      return runElectron(url, outFile, null);
    case 'electron-wayland':
      return runElectron(url, outFile, 'wayland');
    case 'electron-x11':
      return runElectron(url, outFile, 'x11');
    case 'webkit':
      return runPlaywright('webkit', url, outFile, null);
    case 'webkit-wayland':
      return runPlaywright('webkit', url, outFile, 'wayland');
    case 'webkit-x11':
      return runPlaywright('webkit', url, outFile, 'x11');
    case 'chromium':
      return runPlaywright('chromium', url, outFile, null);
    case 'chrome':
      return runPlaywright('chromium', url, outFile, null, { channel: 'chrome' });
    case 'chrome-wayland':
      return runPlaywright('chromium', url, outFile, null, { channel: 'chrome', ozone: 'wayland' });
    case 'chrome-x11':
      return runPlaywright('chromium', url, outFile, null, { channel: 'chrome', ozone: 'x11' });
    default:
      throw new Error(`unknown target ${target}`);
  }
}

async function main() {
  if (args['no-build'] !== true) {
    const { build } = await import('vite');
    await build({ configFile: join(here, 'vite.config.mts') });
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');
  const outDir = join(here, 'results', stamp);
  mkdirSync(outDir, { recursive: true });
  const { server, base } = await serve(join(here, 'dist'));
  let stopCompositor = () => undefined;
  if (headless) {
    for (const sig of ['SIGINT', 'SIGTERM']) {
      process.on(sig, () => process.exit(130));
    }
    stopCompositor = await startHeadlessCompositor();
  }

  const header = [
    `# Spike A results ${stamp}`,
    '',
    `Host: ${platform()} ${release()} ${arch()}, ${cpus()[0]?.model ?? '?'}, session=${String(
      process.env.XDG_SESSION_TYPE ?? 'n/a',
    )}`,
    `Display: ${JSON.stringify(displayInfo)}`,
    `Params: ${query.toString() || 'defaults (mb=32, reps=3, samples=1000, scrollback=10000)'}, window=${windowArg}`,
    '',
    ...TABLE_HEADER,
  ];
  const rows = [];
  for (const target of targets) {
    for (const renderer of renderers) {
      const q = new URLSearchParams(query);
      q.set('renderer', renderer);
      const url = `${base}?${q.toString()}`;
      const outFile = join(outDir, `${target}-${renderer}.json`);
      console.log(`[bench] ${target} / ${renderer} ...`);
      // A run fails fast when requestAnimationFrame stalls (window occluded on Wayland, see
      // bench/src/main.ts), so retry a few times before giving up on this combination.
      for (let attempt = 1; attempt <= attempts; attempt++) {
        try {
          await ensureNoOverview();
          const rep = await runTarget(target, url, outFile);
          rep.harness.display ??= displayInfo;
          writeFileSync(outFile, JSON.stringify(rep, null, 2));
          rows.push(summaryRow(target, renderer, rep));
          console.log(`[bench] ${target} / ${renderer} done (attempt ${String(attempt)})`);
          break;
        } catch (e) {
          console.error(`[bench] ${target} / ${renderer} attempt ${String(attempt)} failed:`, e);
          if (attempt === attempts) {
            rows.push(`| ${target} | ${renderer} | FAILED: ${String(e?.message ?? e)} |`);
          }
        }
      }
    }
  }
  server.close();
  stopCompositor();
  const md = [...header, ...rows, ''].join('\n');
  writeFileSync(join(outDir, 'summary.md'), md);
  console.log(`\n${md}\nResults: ${outDir}`);
}

if (typeof args.summarize === 'string') {
  // Rebuild summary.md of an earlier (possibly interrupted) run from its result JSONs; no
  // build, no browsers. The summary is only written at the end of a run, so a run that was
  // stopped part-way has JSON files but no summary.md.
  const dir = args.summarize;
  // Never overwrite the summary a finished run wrote.
  const out = join(dir, existsSync(join(dir, 'summary.md')) ? 'summary.rebuilt.md' : 'summary.md');
  const md = summarizeDir(dir);
  writeFileSync(out, md);
  console.log(`${md}\nWrote ${out}`);
} else {
  main().catch((e) => {
    console.error(e);
    process.exit(1);
  });
}
