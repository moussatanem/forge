import { contextBridge } from 'electron';
import { BRIDGE_KEY, type ForgeBridge } from '../shared/bridge';
import { pickVersions } from './versions';

// Minimal, typed bridge. The renderer gets data only: no ipcRenderer, no Node APIs.
const bridge: ForgeBridge = Object.freeze({
  versions: pickVersions(process.versions),
});

contextBridge.exposeInMainWorld(BRIDGE_KEY, bridge);
