import { defineConfig } from 'astro/config';
import svelte from '@astrojs/svelte';

// Everything is a file: scripts and styles are never inlined, so the CSP can forbid inline code.
export default defineConfig({
  integrations: [svelte()],
  build: { inlineStylesheets: 'never', format: 'file' },
  devToolbar: { enabled: false },
  vite: { build: { assetsInlineLimit: 0 } },
});
