import type { JsonValue, MethodName, MethodParams, MethodResult } from '@forge/protocol';
import type { ForgeBridge } from '../../shared/bridge';

/** Daemon (or IPC-layer) error with its JSON-RPC code. */
export class DaemonError extends Error {
  override name = 'DaemonError';
  constructor(
    readonly code: number,
    message: string,
    /** Structured detail from the daemon (e.g. `installHint` for HarnessUnavailable). */
    readonly data?: JsonValue,
  ) {
    super(message);
  }
}

/** Calls a daemon method through the bridge; throws `DaemonError` on failure. */
export async function call<M extends MethodName>(
  method: M,
  params: MethodParams<M>,
  bridge: ForgeBridge = window.forge,
): Promise<MethodResult<M>> {
  const outcome = await bridge.rpc(method, params);
  if (outcome.ok) return outcome.result;
  throw new DaemonError(outcome.error.code, outcome.error.message, outcome.error.data);
}
