import {
  ErrorCode,
  METHODS,
  type MethodName,
  type MethodParams,
  type MethodResult,
  type RpcError,
} from '@forge/protocol';
import type { IpcMainEvent, IpcMainInvokeEvent, WebContents } from 'electron';
import { IpcChannel, type RpcOutcome } from '../../shared/bridge';
import { DaemonRpcError } from './client';

/**
 * Methods the renderer may call: the generated allowlist minus the handshake, which main
 * performs itself (the renderer never sees the daemon token).
 */
export const RENDERER_METHODS: ReadonlySet<string> = new Set<MethodName>(
  METHODS.filter((m) => m !== 'system.hello'),
);

export function isRendererMethod(method: unknown): method is MethodName {
  return typeof method === 'string' && RENDERER_METHODS.has(method);
}

/** Minimal view of an IPC sender used for the trust check (testable without Electron). */
export interface SenderInfo {
  /** URL of the sending frame; null if the frame is gone. */
  readonly frameUrl: string | null;
  /** True if the sending frame is a top-level frame. */
  readonly isTopFrame: boolean;
  /** True if the sender is the app's own window. */
  readonly isAppWindow: boolean;
}

/**
 * Returns a predicate accepting the app's renderer only: the dev server origin in dev,
 * else exactly the bundled index.html.
 */
export function trustedUrlMatcher(
  devUrl: string | undefined,
  indexUrl: string,
): (u: string) => boolean {
  if (devUrl !== undefined) {
    const origin = new URL(devUrl).origin;
    return (u) => URL.canParse(u) && new URL(u).origin === origin;
  }
  const index = new URL(indexUrl);
  return (u) => {
    if (!URL.canParse(u)) return false;
    const url = new URL(u);
    return url.protocol === 'file:' && url.pathname === index.pathname;
  };
}

export function isTrustedSender(s: SenderInfo, isTrustedUrl: (u: string) => boolean): boolean {
  return s.isAppWindow && s.isTopFrame && s.frameUrl !== null && isTrustedUrl(s.frameUrl);
}

/** What the IPC layer needs from the daemon client. */
export interface RpcBackend {
  request<M extends MethodName>(method: M, params: MethodParams<M>): Promise<MethodResult<M>>;
}

function toRpcError(err: unknown): RpcError {
  if (err instanceof DaemonRpcError) return err.toRpcError();
  return {
    code: ErrorCode.InternalError,
    message: err instanceof Error ? err.message : String(err),
  };
}

/** Validates and forwards one renderer RPC call. Never throws. */
export async function handleRpc(
  backend: RpcBackend,
  sender: SenderInfo,
  isTrustedUrl: (u: string) => boolean,
  method: unknown,
  params: unknown,
): Promise<RpcOutcome<MethodName>> {
  if (!isTrustedSender(sender, isTrustedUrl)) {
    return { ok: false, error: { code: ErrorCode.Unauthorized, message: 'untrusted sender' } };
  }
  if (!isRendererMethod(method)) {
    return {
      ok: false,
      error: { code: ErrorCode.MethodNotFound, message: `method not allowed: ${String(method)}` },
    };
  }
  try {
    const result = await backend.request(method, params as never);
    return { ok: true, result };
  } catch (err) {
    return { ok: false, error: toRpcError(err) };
  }
}

/** Validates a PTY write coming from the renderer. */
export function isValidWrite(channel: unknown, data: unknown): data is string | Uint8Array {
  return (
    typeof channel === 'number' &&
    Number.isInteger(channel) &&
    channel > 0 &&
    channel <= 0xffffffff &&
    (typeof data === 'string' || data instanceof Uint8Array)
  );
}

/**
 * Channels attached on behalf of each renderer, for the current daemon connection only:
 * - so they can be detached when that renderer reloads or goes away (they would otherwise keep
 *   streaming output to nobody);
 * - so a renderer can only write to channels it attached. Channel numbers restart at 1 on each
 *   connection, so a stale channel number would otherwise reach another session.
 */
export class ChannelTracker {
  private readonly byOwner = new Map<number, Set<number>>();
  /** Epoch of the ready connection; null while there is none (nothing can be added). */
  private epochValue: number | null = null;

  /** Epoch to pass to `add` for a request started now. */
  get epoch(): number | null {
    return this.epochValue;
  }

  /**
   * Follows the daemon connection. Any change (lost, or a new handshake) forgets every channel:
   * the old ones died with their connection.
   */
  setConnection(state: { readonly status: string; readonly epoch: number }): void {
    const next = state.status === 'ready' ? state.epoch : null;
    if (next === this.epochValue) return;
    this.epochValue = next;
    this.byOwner.clear();
  }

  /** Records `channel` for `owner` if it was attached on the current connection (`epoch`). */
  add(owner: number, channel: number, epoch: number | null): void {
    if (epoch === null || epoch !== this.epochValue) return;
    let set = this.byOwner.get(owner);
    if (set === undefined) {
      set = new Set();
      this.byOwner.set(owner, set);
    }
    set.add(channel);
  }

  /** True if `owner` attached `channel` on the current connection. */
  has(owner: number, channel: number): boolean {
    return this.byOwner.get(owner)?.has(channel) ?? false;
  }

  remove(owner: number, channel: number): void {
    this.byOwner.get(owner)?.delete(channel);
  }

  /** Forgets and returns every channel of `owner`. */
  take(owner: number): number[] {
    const set = this.byOwner.get(owner);
    this.byOwner.delete(owner);
    return set === undefined ? [] : [...set];
  }

  /** Forgets `channel` whoever owns it (the daemon detached it on its own). */
  forget(channel: number): void {
    for (const set of this.byOwner.values()) set.delete(channel);
  }
}

export interface IpcDeps {
  readonly ipcMain: Electron.IpcMain;
  readonly backend: RpcBackend & { write(channel: number, data: string | Uint8Array): void };
  readonly isTrustedUrl: (u: string) => boolean;
  /** The app window's webContents, if it exists. */
  readonly appContents: () => WebContents | null;
  readonly getConnection: () => unknown;
  readonly isDev: boolean;
  readonly tracker: ChannelTracker;
}

export function senderInfo(
  event: IpcMainEvent | IpcMainInvokeEvent,
  appContents: WebContents | null,
): SenderInfo {
  const frame = event.senderFrame;
  return {
    frameUrl: frame?.url ?? null,
    isTopFrame: frame !== null && frame.parent === null,
    isAppWindow: appContents !== null && event.sender === appContents,
  };
}

/** Registers every IPC handler of the bridge. */
export function registerIpc(deps: IpcDeps): void {
  const { ipcMain, backend, isTrustedUrl, tracker } = deps;
  const trusted = (e: IpcMainEvent | IpcMainInvokeEvent): boolean =>
    isTrustedSender(senderInfo(e, deps.appContents()), isTrustedUrl);

  ipcMain.handle(IpcChannel.Rpc, async (event, method: unknown, params: unknown) => {
    // A channel from a request that straddled a reconnect belongs to a dead connection.
    const epoch = tracker.epoch;
    const outcome = await handleRpc(
      backend,
      senderInfo(event, deps.appContents()),
      isTrustedUrl,
      method,
      params,
    );
    if (outcome.ok && method === 'session.attach') {
      const { channel } = outcome.result as MethodResult<'session.attach'>;
      tracker.add(event.sender.id, channel, epoch);
    } else if (outcome.ok && method === 'session.detach') {
      tracker.remove(event.sender.id, (params as MethodParams<'session.detach'>).channel);
    }
    return outcome;
  });

  ipcMain.on(IpcChannel.Write, (event, channel: unknown, data: unknown) => {
    if (!trusted(event) || !isValidWrite(channel, data)) return;
    // Only channels this renderer attached on the current connection.
    if (!tracker.has(event.sender.id, channel as number)) return;
    backend.write(channel as number, data);
  });

  ipcMain.handle(IpcChannel.ConnectionGet, (event) =>
    trusted(event) ? deps.getConnection() : null,
  );

  ipcMain.on(IpcChannel.ToggleDevTools, (event) => {
    if (deps.isDev && trusted(event)) event.sender.toggleDevTools();
  });
}

/** Detaches every channel a renderer attached (on reload, crash or close). */
export function detachOwner(tracker: ChannelTracker, backend: RpcBackend, owner: number): void {
  for (const channel of tracker.take(owner)) {
    backend.request('session.detach', { channel }).catch(() => {
      // Channel already gone with its session or connection: nothing to do.
    });
  }
}
