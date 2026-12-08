import { spawn } from 'node:child_process';
import { access, constants, mkdir, open, readFile, truncate } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import type { DaemonReady } from '@forge/protocol';
import { DaemonLaunchError, type Connector } from './client';
import { UdsTransport } from './transport';

/** Where a running daemon listens. */
export interface DaemonEndpoint {
  readonly socketPath: string;
  readonly tokenPath: string;
}

/** Socket and token file names inside the daemon runtime dir (crates/forged/src/paths.rs). */
const SOCKET_NAME = 'forged.sock';
const TOKEN_NAME = 'forged.token';
const STDERR_LIMIT = 8 * 1024;
/** The stderr log is truncated at launch once it grows past this. */
const STDERR_LOG_MAX = 1024 * 1024;

export interface BinaryLocation {
  readonly env: NodeJS.ProcessEnv;
  readonly isPackaged: boolean;
  /** `app.getAppPath()`: apps/desktop in dev. */
  readonly appPath: string;
  /** `process.resourcesPath` in packaged builds. */
  readonly resourcesPath: string;
}

/**
 * Packaged: always the bundled binary (`FORGE_DAEMON_BIN` is ignored, so the environment cannot
 * swap the daemon). Unpackaged: `FORGE_DAEMON_BIN`, else `<repo>/target/debug/forged`.
 */
export function resolveDaemonBinary(loc: BinaryLocation): string {
  if (loc.isPackaged) return join(loc.resourcesPath, 'forged');
  const override = loc.env['FORGE_DAEMON_BIN'];
  if (override !== undefined && override !== '') return resolve(override);
  return resolve(loc.appPath, '..', '..', 'target', 'debug', 'forged');
}

/** Parses the daemon's `DaemonReady` stdout line, or returns null if `line` is not one. */
export function parseReadyLine(line: string): DaemonReady | null {
  let v: unknown;
  try {
    v = JSON.parse(line);
  } catch {
    return null;
  }
  if (typeof v !== 'object' || v === null) return null;
  const r = v as Partial<DaemonReady>;
  if (
    r.event !== 'ready' ||
    typeof r.socketPath !== 'string' ||
    typeof r.tokenPath !== 'string' ||
    typeof r.pid !== 'number' ||
    typeof r.protocolVersion !== 'number' ||
    typeof r.daemonVersion !== 'string'
  ) {
    return null;
  }
  return r as DaemonReady;
}

/**
 * A second `forged` exits with "already running (lock <path> is held)". The lock lives in the
 * runtime dir next to the socket and token, so the endpoint of the running daemon follows.
 * Parsing a message is brittle; a structured already-running reply from forged would be better.
 */
export function endpointFromAlreadyRunning(stderr: string): DaemonEndpoint | null {
  const m = /already running \(lock (.+?) is held\)/.exec(stderr);
  const lock = m?.[1];
  if (lock === undefined) return null;
  const dir = dirname(lock);
  return { socketPath: join(dir, SOCKET_NAME), tokenPath: join(dir, TOKEN_NAME) };
}

/** Environment for the daemon: ours, minus Electron/Vite internals that shells should not see. */
export function daemonEnv(env: NodeJS.ProcessEnv): NodeJS.ProcessEnv {
  const out: NodeJS.ProcessEnv = {};
  for (const [k, v] of Object.entries(env)) {
    if (v === undefined || k.startsWith('ELECTRON_') || k.startsWith('VITE_')) continue;
    out[k] = v;
  }
  return out;
}

export interface LauncherOptions {
  readonly binaryPath: string;
  readonly env: NodeJS.ProcessEnv;
  /**
   * File the daemon's stderr is appended to (resolved at launch). A file, not a pipe: the
   * daemon outlives the app and must never write to a closed pipe.
   */
  readonly stderrLogPath: () => string;
  readonly readyTimeoutMs?: number;
}

/** Opens the stderr log for appending; returns its handle and where this launch's output starts. */
async function openStderrLog(
  path: string,
): Promise<{ fd: number; from: number; close: () => Promise<void> }> {
  await mkdir(dirname(path), { recursive: true });
  const handle = await open(path, 'a');
  let from = (await handle.stat()).size;
  if (from > STDERR_LOG_MAX) {
    // O_APPEND writers (older daemons included) continue at the new end.
    await truncate(path, 0);
    from = 0;
  }
  return { fd: handle.fd, from, close: () => handle.close() };
}

/** The tail of what was appended to `path` since offset `from`. */
export async function readStderrSince(path: string, from: number): Promise<string> {
  let text: Buffer;
  try {
    text = await readFile(path);
  } catch {
    return '';
  }
  const start = Math.max(from > text.length ? 0 : from, text.length - STDERR_LIMIT);
  return text.subarray(start).toString('utf8');
}

/**
 * Finds or starts `forged` and opens connections to it.
 *
 * The spawned daemon is detached and never killed by the app: sessions must survive the UI
 * (quit the app, relaunch, and the shells are still there). Stop it with SIGTERM/SIGINT.
 */
export class DaemonLauncher {
  private endpoint: DaemonEndpoint | null = null;

  constructor(private readonly opts: LauncherOptions) {}

  /** A `Connector` for `DaemonClient`: reuse the known daemon, else (re)launch it. */
  readonly connect: Connector = async () => {
    if (this.endpoint !== null) {
      try {
        return await openEndpoint(this.endpoint);
      } catch {
        // Daemon gone (crashed or stopped): fall through and start a new one.
      }
    }
    this.endpoint = await this.launch();
    return openEndpoint(this.endpoint);
  };

  /** Starts a new daemon and waits for its ready line (or adopts an already running one). */
  async launch(): Promise<DaemonEndpoint> {
    const bin = this.opts.binaryPath;
    try {
      await access(bin, constants.X_OK);
    } catch {
      throw new DaemonLaunchError(
        `forged not found at ${bin}. Build it with \`cargo build -p forged\` (or set FORGE_DAEMON_BIN).`,
      );
    }
    const timeoutMs = this.opts.readyTimeoutMs ?? 10_000;
    const logPath = this.opts.stderrLogPath();
    const log = await openStderrLog(logPath);
    let child: ReturnType<typeof spawn>;
    try {
      child = spawn(bin, [], {
        env: daemonEnv(this.opts.env),
        detached: true,
        stdio: ['ignore', 'pipe', log.fd],
      });
    } finally {
      // The child holds its own copy of the descriptor.
      await log.close();
    }
    const stdoutStream = child.stdout;
    if (stdoutStream === null) throw new DaemonLaunchError('cannot read forged stdout');
    return new Promise<DaemonEndpoint>((resolvePromise, reject) => {
      let stdout = '';
      let settled = false;
      const settle = (fn: () => void): void => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        // Let the daemon outlive us: stop reading stdout (it prints nothing after the ready
        // line) and drop our reference. Stderr goes to the log file, never to a pipe.
        stdoutStream.destroy();
        child.unref();
        fn();
      };
      const timer = setTimeout(() => {
        settle(() => {
          reject(
            new DaemonLaunchError(`forged did not become ready within ${String(timeoutMs)} ms`),
          );
        });
      }, timeoutMs);

      stdoutStream.setEncoding('utf8');
      stdoutStream.on('data', (chunk: string) => {
        stdout += chunk;
        let nl = stdout.indexOf('\n');
        while (nl >= 0) {
          const ready = parseReadyLine(stdout.slice(0, nl).trim());
          stdout = stdout.slice(nl + 1);
          if (ready !== null) {
            settle(() => {
              resolvePromise({ socketPath: ready.socketPath, tokenPath: ready.tokenPath });
            });
            return;
          }
          nl = stdout.indexOf('\n');
        }
      });
      child.on('error', (err) => {
        settle(() => {
          reject(new DaemonLaunchError(`cannot start forged: ${err.message}`));
        });
      });
      child.on('close', (code) => {
        settle(() => {
          void readStderrSince(logPath, log.from).then((stderr) => {
            const existing = endpointFromAlreadyRunning(stderr);
            if (existing !== null) {
              resolvePromise(existing);
              return;
            }
            const tail = stderr.trim().split('\n').slice(-3).join(' | ');
            reject(
              new DaemonLaunchError(
                `forged exited (code ${String(code)}): ${tail} (log: ${logPath})`,
              ),
            );
          });
        });
      });
    });
  }
}

async function openEndpoint(
  ep: DaemonEndpoint,
): Promise<{ transport: UdsTransport; token: string }> {
  const token = (await readFile(ep.tokenPath, 'utf8')).trim();
  const transport = await UdsTransport.connect(ep.socketPath);
  return { transport, token };
}
