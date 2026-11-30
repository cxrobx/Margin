import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { fileURLToPath } from 'node:url';
const page = name => fileURLToPath(new URL(`renderer/${name}.html`, import.meta.url));
export default defineConfig({
  root: 'renderer',
  base: './',
  plugins: [react()],
  clearScreen: false,
  build: { outDir: '../dist', emptyOutDir: true, target: 'safari16', rollupOptions: { input: { index: page('index'), edge: page('edge') } } },
  server: { host: '127.0.0.1', port: 5173, strictPort: true }
});
