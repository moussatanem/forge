import type { ForgeBridge } from '../../shared/bridge';

declare global {
  interface Window {
    readonly forge: ForgeBridge;
  }
}

export {};
