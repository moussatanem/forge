import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';

// Standalone build for the Spike A renderer benchmark. Output goes to bench/dist and is never
// part of the electron-vite production bundle (out/).
export default defineConfig({
  root: fileURLToPath(new URL('.', import.meta.url)),
  base: './',
  logLevel: 'warn',
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2023',
  },
});
