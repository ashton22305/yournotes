// The build fails if any page would break the Content Security Policy.
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

const bad = [];
const walk = (dir) =>
  readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? walk(join(dir, e.name)) : [join(dir, e.name)],
  );
for (const file of walk('dist').filter((f) => f.endsWith('.html'))) {
  const html = readFileSync(file, 'utf8');
  if (/<script(?![^>]*\ssrc=)[^>]*>/i.test(html)) bad.push(`${file}: inline script`);
  if (/<style[\s>]/i.test(html)) bad.push(`${file}: inline style element`);
  if (/<[^>]+\s(style|on[a-z]+)\s*=/i.test(html)) bad.push(`${file}: inline attribute`);
}
if (bad.length) {
  console.error(bad.join('\n'));
  process.exit(1);
}
console.log('CSP check passed');
