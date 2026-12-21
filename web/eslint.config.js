import js from '@eslint/js';
import astro from 'eslint-plugin-astro';
import svelte from 'eslint-plugin-svelte';
import globals from 'globals';
import ts from 'typescript-eslint';

export default ts.config(
  { ignores: ['dist/', '.astro/', 'node_modules/'] },
  js.configs.recommended,
  ...ts.configs.strictTypeChecked,
  ...svelte.configs['flat/recommended'],
  ...astro.configs.recommended,
  {
    languageOptions: {
      globals: globals.browser,
      parserOptions: { projectService: true, extraFileExtensions: ['.svelte', '.astro'] },
    },
    rules: {
      // Model answers and file names reach the page; nothing may be written as HTML.
      'svelte/no-at-html-tags': 'error',
      '@typescript-eslint/no-floating-promises': 'error',
      // One-line handlers such as onclick={() => remove(n)} are how Svelte handlers are written.
      '@typescript-eslint/no-confusing-void-expression': ['error', { ignoreArrowShorthand: true }],
      '@typescript-eslint/restrict-template-expressions': ['error', { allowNumber: true }],
      // The same limits as the Rust code (clippy.toml).
      complexity: ['error', 15],
      'max-lines-per-function': ['error', { max: 20, skipBlankLines: true, skipComments: true }],
      'max-params': ['error', 5],
      eqeqeq: ['error', 'always'],
      'no-restricted-syntax': [
        'error',
        { selector: "AssignmentExpression[left.property.name='innerHTML']", message: 'Do not write HTML.' },
        { selector: "AssignmentExpression[left.property.name='outerHTML']", message: 'Do not write HTML.' },
        { selector: "CallExpression[callee.property.name='insertAdjacentHTML']", message: 'Do not write HTML.' },
        {
          selector: "CallExpression[callee.object.name='document'][callee.property.name='write']",
          message: 'Do not write HTML.',
        },
      ],
    },
  },
  {
    files: ['**/*.svelte', '**/*.svelte.ts'],
    languageOptions: { parserOptions: { parser: ts.parser } },
  },
  // A scenario reads top to bottom, as a person would do it; the same is allowed in Rust tests.
  { files: ['tests/**'], rules: { 'max-lines-per-function': 'off' } },
  { files: ['scripts/**', '*.config.js', '*.config.mjs'], languageOptions: { globals: globals.node } },
  { files: ['**/*.js', '**/*.mjs'], ...ts.configs.disableTypeChecked },
);
