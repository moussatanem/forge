// Shape of the API the preload script exposes on `window.forge`, plus the IPC channel names
// between preload and main. UI-local only: every daemon protocol type comes from
// @forge/protocol (generated from Rust) and is never redefined here.
import type { Event, MethodName, MethodParams, MethodResult, RpcError } from '@forge/protocol';

/** Runtime versions of the Electron shell, for the About screen and bug reports. */
export interface ForgeVersions {
  readonly electron: string;
  readonly chrome: string;
  readonly node: string;
}

/**
 * State of main's connection to `forged`.
 * - `connecting`: launching the daemon or (re)connecting to it.
 * - `ready`: handshake done, events subscribed.
 * - `lost`: connection dropped; main retries with backoff.
 * - `incompatible`: the daemon speaks another protocol version; no retry.
 * - `failed`: the daemon cannot be started (e.g. binary missing); `detail` says why.
 */
export type ConnectionStatus = 'connecting' | 'ready' | 'lost' | 'incompatible' | 'failed';

export interface ConnectionState {
  readonly status: ConnectionStatus;
  /** Daemon build version, once known. */
  readonly daemonVersion?: string;
  /** Human-readable reason for `lost`, `incompatible` and `failed`. */
  readonly detail?: string;
  /** Increments on every successful handshake. Channels from older epochs are dead. */
  readonly epoch: number;
}

/**
 * Outcome of an RPC call as it crosses the context bridge. Errors are returned as data because
 * Electron's context bridge drops every property of a thrown Error except `message`.
 */
export type RpcOutcome<M extends MethodName> =
  | { readonly ok: true; readonly result: MethodResult<M> }
  | { readonly ok: false; readonly error: RpcError };

export type Unsubscribe = () => void;

export interface ForgeBridge {
  readonly versions: ForgeVersions;
  /** Calls a daemon method. Main rejects methods outside the generated allowlist. */
  rpc<M extends MethodName>(method: M, params: MethodParams<M>): Promise<RpcOutcome<M>>;
  /** Daemon events (topics `sessions`, `agents` and `inbox`, subscribed by main). */
  onEvent(cb: (event: Event) => void): Unsubscribe;
  /** Sends input on a PTY channel obtained from `session.attach`. */
  write(channel: number, data: string | Uint8Array): void;
  /** PTY output for one channel, batched by main. */
  onOutput(channel: number, cb: (data: Uint8Array) => void): Unsubscribe;
  /** Connection state; the callback is also invoked once with the current state. */
  onConnection(cb: (state: ConnectionState) => void): Unsubscribe;
  /** Opens or closes devtools. Ignored in packaged builds. */
  toggleDevTools(): void;
  /**
   * Native folder picker. Resolves to the chosen absolute path, or null when cancelled (always
   * null in headless/e2e runs, which never show a window).
   */
  pickDirectory(defaultPath?: string): Promise<string | null>;
  /**
   * Creates a fresh, empty directory under the system temp dir (for the Demo agent, so it never
   * points at a real project by accident) and resolves to its absolute path.
   */
  createScratchDir(): Promise<string>;
  /**
   * Shows a desktop notification if the window is not focused. Ignored in headless/e2e runs.
   * Clicking it brings the window to the front.
   */
  notify(note: DesktopNote): void;
}

/** A desktop notification request (plain text, length-capped by main). */
export interface DesktopNote {
  readonly title: string;
  readonly body: string;
}

/** Key under which the bridge is exposed in the renderer's main world. */
export const BRIDGE_KEY = 'forge';

/** IPC channel names (preload <-> main). */
export const IpcChannel = {
  Rpc: 'forge:rpc',
  Write: 'forge:write',
  Output: 'forge:output',
  Event: 'forge:event',
  Connection: 'forge:connection',
  ConnectionGet: 'forge:connection:get',
  ToggleDevTools: 'forge:devtools:toggle',
  PickDirectory: 'forge:os:pick-directory',
  CreateScratchDir: 'forge:os:scratch-dir',
  Notify: 'forge:os:notify',
} as const;
