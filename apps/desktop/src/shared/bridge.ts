// Shape of the API the preload script exposes on `window.forge`.
// UI-local (not part of the daemon protocol): daemon types come from @forge/protocol.

/** Runtime versions of the Electron shell, for the About screen and bug reports. */
export interface ForgeVersions {
  readonly electron: string;
  readonly chrome: string;
  readonly node: string;
}

export interface ForgeBridge {
  readonly versions: ForgeVersions;
}

/** Key under which the bridge is exposed in the renderer's main world. */
export const BRIDGE_KEY = 'forge';
