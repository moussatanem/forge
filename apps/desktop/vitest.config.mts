import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    include: [
      'src/**/*.test.ts',
      'src/**/*.test.tsx',
      'bench/src/**/*.test.ts',
      'bench/*.test.mjs',
      'vite-plugins/**/*.test.ts',
    ],
    environment: 'node',
  },
});
