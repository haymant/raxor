import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { fileURLToPath } from 'node:url';

// Resolve the workspace package from source so `pnpm dev:ui` works on a
// fresh clone without building @raxor.ai/react first (and without it being
// published to npm). Published consumers use the package's dist exports.
const reactPkg = fileURLToPath(new URL('../../packages/raxor-react/', import.meta.url));

export default defineConfig({
  plugins: [react()],
  server: { host: '127.0.0.1', port: 5173 },
  resolve: {
    alias: [
      { find: /^@raxor\.ai\/react\/styles\.css$/, replacement: `${reactPkg}src/styles.css` },
      { find: /^@raxor\.ai\/react\/headless$/, replacement: `${reactPkg}src/headless.ts` },
      { find: /^@raxor\.ai\/react$/, replacement: `${reactPkg}src/index.ts` },
    ],
  },
});
