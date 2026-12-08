// Spawns fake `forged` shell scripts in a throwaway temp dir to check how the launcher wires
// the daemon's stdio. POSIX only (Linux and macOS).
import { chmod, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { DaemonLauncher } from './launcher';

let dir: string;

beforeEach(async () => {
  dir = await mkdtemp(join(tmpdir(), 'forge-launcher-'));
});
afterEach(async () => {
  await rm(dir, { recursive: true, force: true });
});

async function fakeDaemon(body: string): Promise<string> {
  const bin = join(dir, 'forged');
  await writeFile(bin, `#!/bin/sh\n${body}\n`);
  await chmod(bin, 0o755);
  return bin;
}

function launcher(bin: string): DaemonLauncher {
  return new DaemonLauncher({
    binaryPath: bin,
    env: { PATH: process.env['PATH'] ?? '/usr/bin:/bin' },
    stderrLogPath: () => join(dir, 'logs', 'forged-stderr.log'),
    readyTimeoutMs: 5_000,
  });
}

async function waitForFile(path: string, timeoutMs = 5_000): Promise<void> {
  const end = Date.now() + timeoutMs;
  for (;;) {
    try {
      await stat(path);
      return;
    } catch {
      if (Date.now() > end) throw new Error(`timed out waiting for ${path}`);
      await new Promise((r) => setTimeout(r, 25));
    }
  }
}

describe('DaemonLauncher.launch', () => {
  it('keeps the daemon stderr writable after ready', async () => {
    const ready = JSON.stringify({
      event: 'ready',
      socketPath: join(dir, 'forged.sock'),
      tokenPath: join(dir, 'forged.token'),
      pid: 1,
      protocolVersion: 1,
      daemonVersion: '0.0.0',
    });
    const marker = join(dir, 'done');
    // Writes to stderr after the launcher has let go; a closed pipe would kill it (SIGPIPE)
    // before it writes the marker.
    const bin = await fakeDaemon(
      `echo '${ready}'\nsleep 0.3\necho late-stderr >&2\necho ok > '${marker}'`,
    );
    await expect(launcher(bin).launch()).resolves.toEqual({
      socketPath: join(dir, 'forged.sock'),
      tokenPath: join(dir, 'forged.token'),
    });
    await waitForFile(marker);
    expect(await readFile(join(dir, 'logs', 'forged-stderr.log'), 'utf8')).toContain('late-stderr');
  });

  it('adopts an already running daemon from this launch stderr only', async () => {
    const logPath = join(dir, 'logs', 'forged-stderr.log');
    const bin = await fakeDaemon(
      `echo "forged: another forged is already running (lock ${dir}/rt/forged.lock is held)" >&2\nexit 1`,
    );
    await expect(launcher(bin).launch()).resolves.toEqual({
      socketPath: join(dir, 'rt', 'forged.sock'),
      tokenPath: join(dir, 'rt', 'forged.token'),
    });
    // A later failure must not be mistaken for the earlier "already running" line.
    await writeFile(bin, '#!/bin/sh\necho "forged: boom" >&2\nexit 2\n');
    await expect(launcher(bin).launch()).rejects.toThrow(/code 2\): forged: boom/);
    expect(await readFile(logPath, 'utf8')).toContain('already running');
  });
});
