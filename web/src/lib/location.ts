// Where in a file or note something is: how it is named, linked and found again.
import type { Citation, Location, Unit } from './api';

function lineRange([from, to]: [number, number]): string {
  return from === to ? `line ${from}` : `lines ${from} to ${to}`;
}

export function locationName(at: Location): string {
  if ('page' in at) return `page ${at.page}`;
  if ('slide' in at) return `slide ${at.slide}`;
  if ('lines' in at) return lineRange(at.lines);
  const paragraph = `paragraph ${at.paragraph}`;
  return at.heading ? `${at.heading}, ${paragraph}` : paragraph;
}

/** Where a citation leads, or nothing once what it cites is deleted. A PDF opens at its page, and
 *  a picture, or text read from one, opens the picture. */
export function citationHref({ file, note, location, picture }: Citation): string | null {
  if (picture) return `/api/pictures/${picture}`;
  const at = JSON.stringify(location);
  if (note) return `/viewer?${new URLSearchParams({ note: note.id, version: note.version, at }).toString()}`;
  if (!file) return null;
  if ('page' in location) return `/api/sources/${file}/original#page=${location.page}`;
  return `/viewer?${new URLSearchParams({ file, at }).toString()}`;
}

/** The cited location as the viewer's address carries it. */
export function readLocation(text: string | null): Location | null {
  try {
    const at: unknown = JSON.parse(text ?? 'null');
    return typeof at === 'object' ? (at as Location | null) : null;
  } catch {
    return null;
  }
}

function sameNumberOrSection(unit: Location, at: Location): boolean {
  if ('page' in at) return 'page' in unit && unit.page === at.page;
  if ('slide' in at) return 'slide' in unit && unit.slide === at.slide;
  return 'heading' in at && 'heading' in unit && unit.heading === at.heading;
}

function holds(unit: Location, at: Location): boolean {
  if (!('lines' in at)) return sameNumberOrSection(unit, at);
  const first = at.lines[0];
  return 'lines' in unit && unit.lines[0] <= first && first <= unit.lines[1];
}

/** Sections of one heading number their paragraphs on: the one that starts nearest before. */
function startsBy(unit: Location, at: Location): boolean {
  return !('paragraph' in at) || !('paragraph' in unit) || unit.paragraph <= at.paragraph;
}

/** The index of the unit that holds the cited location, or -1. */
export const citedUnit = (units: Unit[], at: Location | null) =>
  at ? units.reduce((best, u, i) => (holds(u.location, at) && startsBy(u.location, at) ? i : best), -1) : -1;
