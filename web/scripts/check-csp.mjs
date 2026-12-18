// Fails the build if any page could not run under the strict CSP of DESIGN section 15:
// no inline <script> or <style>, no style="" or on*="" attributes. Astro `client:*` islands emit
// inline scripts, so pages mount Svelte components from a processed <script> instead.
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../dist/', import.meta.url));
const pages = [];
const walk = (d) => {
  for (const name of readdirSync(d)) {
    const p = join(d, name);
    if (statSync(p).isDirectory()) walk(p);
    else if (p.endsWith('.html')) pages.push(p);
  }
};
walk(root);

const bad = [];
for (const page of pages) {
  const html = readFileSync(page, 'utf8');
  for (const m of html.matchAll(/<script\b([^>]*)>/gi)) if (!/\bsrc=/.test(m[1])) bad.push(`${page}: inline <script>`);
  if (/<style\b/i.test(html)) bad.push(`${page}: inline <style>`);
  if (/\sstyle=/i.test(html)) bad.push(`${page}: style attribute`);
  if (/\son[a-z]+=/i.test(html)) bad.push(`${page}: event handler attribute`);
  if (/<astro-island\b/i.test(html)) bad.push(`${page}: client:* island`);
}
if (pages.length === 0) bad.push('no pages built');
if (bad.length) {
  console.error(bad.join('\n'));
  process.exit(1);
}
console.log(`CSP check: ${pages.length} pages clean`);
