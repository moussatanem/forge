import { contextBridge, ipcRenderer, type IpcRendererEvent } from 'electron';
import type { Event, MethodName, MethodParams } from '@forge/protocol';
import {
  BRIDGE_KEY,
  IpcChannel,
  type ConnectionState,
  type DesktopNote,
  type ForgeBridge,
  type RpcOutcome,
} from '../shared/bridge';
import { pickVersions } from './versions';

// Minimal, typed bridge (D-025). The renderer gets functions over a fixed set of IPC channels:
// no ipcRenderer, no Node APIs. Main validates every call again.

type OutputCb = (data: Uint8Array) => void;
const outputListeners = new Map<number, Set<OutputCb>>();
const eventListeners = new Set<(e: Event) => void>();
const connectionListeners = new Set<(s: ConnectionState) => void>();
let lastConnection: ConnectionState | null = null;

ipcRenderer.on(IpcChannel.Output, (_e: IpcRendererEvent, channel: number, data: Uint8Array) => {
  const set = outputListeners.get(channel);
  if (set === undefined) return;
  for (const cb of set) cb(data);
});

ipcRenderer.on(IpcChannel.Event, (_e: IpcRendererEvent, event: Event) => {
  for (const cb of eventListeners) cb(event);
});

function setConnection(state: ConnectionState): void {
  lastConnection = state;
  for (const cb of connectionListeners) cb(state);
}

ipcRenderer.on(IpcChannel.Connection, (_e: IpcRendererEvent, state: ConnectionState) => {
  setConnection(state);
});

void (ipcRenderer.invoke(IpcChannel.ConnectionGet) as Promise<ConnectionState | null>).then(
  (state) => {
    // A push may have arrived first; it is newer than this snapshot.
    if (state !== null && lastConnection === null) setConnection(state);
  },
);

const bridge: ForgeBridge = Object.freeze({
  versions: pickVersions(process.versions),

  rpc<M extends MethodName>(method: M, params: MethodParams<M>): Promise<RpcOutcome<M>> {
    return ipcRenderer.invoke(IpcChannel.Rpc, method, params) as Promise<RpcOutcome<M>>;
  },

  onEvent(cb: (event: Event) => void) {
    eventListeners.add(cb);
    return () => {
      eventListeners.delete(cb);
    };
  },

  write(channel: number, data: string | Uint8Array): void {
    ipcRenderer.send(IpcChannel.Write, channel, data);
  },

  onOutput(channel: number, cb: OutputCb) {
    let set = outputListeners.get(channel);
    if (set === undefined) {
      set = new Set();
      outputListeners.set(channel, set);
    }
    set.add(cb);
    return () => {
      const s = outputListeners.get(channel);
      s?.delete(cb);
      if (s?.size === 0) outputListeners.delete(channel);
    };
  },

  onConnection(cb: (state: ConnectionState) => void) {
    connectionListeners.add(cb);
    if (lastConnection !== null) cb(lastConnection);
    return () => {
      connectionListeners.delete(cb);
    };
  },

  toggleDevTools(): void {
    ipcRenderer.send(IpcChannel.ToggleDevTools);
  },

  pickDirectory(defaultPath?: string): Promise<string | null> {
    return ipcRenderer.invoke(IpcChannel.PickDirectory, defaultPath) as Promise<string | null>;
  },

  createScratchDir(): Promise<string> {
    return ipcRenderer.invoke(IpcChannel.CreateScratchDir) as Promise<string>;
  },

  notify(note: DesktopNote): void {
    ipcRenderer.send(IpcChannel.Notify, { title: note.title, body: note.body });
  },
});

contextBridge.exposeInMainWorld(BRIDGE_KEY, bridge);
