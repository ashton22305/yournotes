import svelte from '@astrojs/svelte';
import { defineConfig } from 'astro/config';

// Static files only, under a strict CSP: no `client:*` islands (they emit inline scripts). Pages mount
// Svelte components from a processed <script>. `npm run build` fails on anything inline.
export default defineConfig({
  integrations: [svelte()],
  output: 'static',
  build: { inlineStylesheets: 'never', format: 'directory' },
  devToolbar: { enabled: false },
  vite: { build: { assetsInlineLimit: 0 } },
});
