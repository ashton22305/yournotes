import { describe, expect, it, vi } from 'vitest';
import type { Citation, Location, Unit } from '../src/lib/api';
import { citationHref, citedUnit, locationName, readLocation } from '../src/lib/location';
import { markdownBlocks } from '../src/lib/markdown';
import { isOffice } from '../src/lib/office';
import { server, refusal } from './server';

const cite = (location: Location, over: Partial<Citation> = {}): Citation => ({
  number: 1,
  file: 'f',
  note: null,
  title: 't',
  location,
  ...over,
});

describe('locations', () => {
  it('are named for a person', () => {
    const names: [Location, string][] = [
      [{ page: 3 }, 'page 3'],
      [{ slide: 2 }, 'slide 2'],
      [{ lines: [4, 4] }, 'line 4'],
      [{ lines: [4, 9] }, 'lines 4 to 9'],
      [{ heading: 'Cells', paragraph: 2 }, 'Cells, paragraph 2'],
      [{ heading: null, paragraph: 1 }, 'paragraph 1'],
    ];
    for (const [at, name] of names) expect(locationName(at)).toBe(name);
  });

  it('link to the PDF page, the viewer, or nowhere once deleted', () => {
    expect(citationHref(cite({ page: 3 }))).toBe('/api/sources/f/original#page=3');
    expect(citationHref(cite({ slide: 2 }))).toContain('/viewer?file=f&at=');
    expect(citationHref(cite({ slide: 2 }, { file: null, note: { id: 'n', version: 'v' } }))).toContain(
      'note=n&version=v',
    );
    expect(citationHref(cite({ page: 1 }, { file: null }))).toBeNull();
    expect(citationHref(cite({ page: 1 }, { picture: 'p1' }))).toBe('/api/pictures/p1');
  });

  it('are read back from the address, if they can be', () => {
    expect(readLocation('{"page":2}')).toEqual({ page: 2 });
    for (const bad of [null, 'nonsense', '5']) expect(readLocation(bad)).toBeNull();
  });

  it('find the unit that holds them', () => {
    const units = (...at: Location[]): Unit[] => at.map((location) => ({ location, text: '' }));
    expect(citedUnit(units({ page: 1 }, { page: 2 }), { page: 2 })).toBe(1);
    expect(citedUnit(units({ slide: 1 }), { slide: 4 })).toBe(-1);
    expect(citedUnit(units({ lines: [1, 60] }, { lines: [61, 90] }), { lines: [70, 71] })).toBe(1);
    const sections = units(
      { heading: 'a', paragraph: 1 },
      { heading: 'b', paragraph: 1 },
      { heading: 'a', paragraph: 3 },
    );
    expect(citedUnit(sections, { heading: 'a', paragraph: 2 })).toBe(0);
    expect(citedUnit(sections, { heading: 'a', paragraph: 5 })).toBe(2);
    expect(citedUnit(sections, null)).toBe(-1);
  });
});

describe('markdown', () => {
  it('makes headings, paragraphs and lists as plain strings', () => {
    expect(markdownBlocks('# One\ntext\nmore\n\n- a\ncontinued\n- b\n1. c\n\n<b>')).toEqual([
      { kind: 'heading', text: 'One' },
      { kind: 'paragraph', text: 'text\nmore' },
      { kind: 'list', ordered: false, items: ['a\ncontinued', 'b'] },
      { kind: 'list', ordered: true, items: ['c'] },
      { kind: 'paragraph', text: '<b>' },
    ]);
  });
});

it('knows Word and PowerPoint by their media type', () => {
  expect(isOffice('application/msword')).toBe(true);
  expect(isOffice('application/vnd.openxmlformats-officedocument.presentationml.presentation')).toBe(true);
  expect(isOffice('application/pdf')).toBe(false);
});

it('shows the Admin link to admins only, and stays quiet when signed out', async () => {
  const hiddenLink = () => {
    const made = Object.assign(document.createElement('a'), { id: 'admin-link', hidden: true });
    document.body.replaceChildren(made);
  };
  hiddenLink();
  const link = () => document.getElementById('admin-link');
  server({ 'GET /api/auth/me': { is_admin: true } });
  await import('../src/lib/header');
  await vi.waitFor(() => expect(link()?.hidden).toBe(false));
  for (const reply of [refusal('no', 403), { is_admin: false }]) {
    vi.resetModules();
    hiddenLink();
    server({ 'GET /api/auth/me': reply });
    await import('../src/lib/header');
    await new Promise((settled) => setTimeout(settled, 10));
    expect(link()?.hidden).toBe(true);
  }
});
