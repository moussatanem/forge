import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'electron-vite';
import { devCspPlugin } from './vite-plugins/dev-csp';

// Entry points follow electron-vite conventions:
//   src/main/index.ts, src/preload/index.ts, src/renderer/index.html  ->  out/{main,preload,renderer}
// No "type": "module" in package.json, so main and preload are emitted as CommonJS.
// This matters for the preload script: sandboxed preloads cannot load ES modules.
export default defineConfig({
  main: {},
  preload: {},
  renderer: {
    plugins: [react(), tailwindcss(), devCspPlugin()],
  },
});
