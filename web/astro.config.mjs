import svelte from '@astrojs/svelte';
import { defineConfig } from 'astro/config';

// Static files only. Strict CSP: scripts and styles are always separate files.
export default defineConfig({
  integrations: [svelte()],
  output: 'static',
  build: { inlineStylesheets: 'never', format: 'directory' },
  devToolbar: { enabled: false },
  vite: { build: { assetsInlineLimit: 0 } },
});
