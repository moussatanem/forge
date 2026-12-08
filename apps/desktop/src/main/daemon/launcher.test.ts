import { describe, expect, it } from 'vitest';
import {
  daemonEnv,
  endpointFromAlreadyRunning,
  parseReadyLine,
  resolveDaemonBinary,
} from './launcher';

describe('launcher helpers', () => {
  it('parses the DaemonReady line', () => {
    const line = JSON.stringify({
      event: 'ready',
      socketPath: '/run/user/1000/forge/forged.sock',
      tokenPath: '/run/user/1000/forge/forged.token',
      pid: 42,
      protocolVersion: 1,
      daemonVersion: '0.1.0',
    });
    expect(parseReadyLine(line)).toMatchObject({
      pid: 42,
      socketPath: '/run/user/1000/forge/forged.sock',
    });
    expect(parseReadyLine('not json')).toBeNull();
    expect(parseReadyLine('{"event":"ready"}')).toBeNull();
    expect(parseReadyLine('null')).toBeNull();
  });

  it('derives the endpoint of an already running daemon', () => {
    const stderr =
      'forged: another forged is already running (lock /tmp/rt dir/forged.lock is held)\n';
    expect(endpointFromAlreadyRunning(stderr)).toEqual({
      socketPath: '/tmp/rt dir/forged.sock',
      tokenPath: '/tmp/rt dir/forged.token',
    });
    expect(endpointFromAlreadyRunning('forged: permission denied')).toBeNull();
  });

  it('resolves the daemon binary', () => {
    const base = { appPath: '/repo/apps/desktop', resourcesPath: '/opt/forge/resources' };
    expect(resolveDaemonBinary({ ...base, env: {}, isPackaged: false })).toBe(
      '/repo/target/debug/forged',
    );
    expect(resolveDaemonBinary({ ...base, env: {}, isPackaged: true })).toBe(
      '/opt/forge/resources/forged',
    );
    expect(
      resolveDaemonBinary({ ...base, env: { FORGE_DAEMON_BIN: '/x/forged' }, isPackaged: false }),
    ).toBe('/x/forged');
    expect(
      resolveDaemonBinary({ ...base, env: { FORGE_DAEMON_BIN: '/x/forged' }, isPackaged: true }),
    ).toBe('/opt/forge/resources/forged');
  });

  it('keeps Electron internals out of the daemon environment', () => {
    expect(
      daemonEnv({ PATH: '/bin', ELECTRON_RENDERER_URL: 'http://x', VITE_X: '1', HOME: '/h' }),
    ).toEqual({ PATH: '/bin', HOME: '/h' });
  });
});
