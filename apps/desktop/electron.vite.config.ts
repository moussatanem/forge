import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'electron-vite';
import { devCspPlugin } from './vite-plugins/dev-csp';

// Entry points follow electron-vite conventions:
//   src/main/index.ts, src/preload/index.ts, src/renderer/index.html  ->  out/{main,preload,renderer}
// No "type": "module" in package.json, so main and preload are emitted as CommonJS.
// This matters for the preload script: sandboxed preloads cannot load ES modules.
// @forge/protocol ships TypeScript sources, so main must bundle it instead of require()-ing it.
const bundleProtocol = { externalizeDeps: { exclude: ['@forge/protocol'] } };

export default defineConfig({
  main: { build: bundleProtocol },
  preload: { build: bundleProtocol },
  renderer: {
    plugins: [react(), tailwindcss(), devCspPlugin()],
  },
});
