<script lang="ts">
  import { api, message, type NoteVersion, type SourceFile, type Unit } from '../lib/api';
  import { citedUnit, locationName, readLocation } from '../lib/location';

  type Shown = { title: string; units: Unit[]; facts: string[]; download: string | null };

  const query = new URLSearchParams(location.search);
  const at = readLocation(query.get('at'));
  // Word and PowerPoint files, told by their media type.
  const OFFICE = /word|powerpoint|presentation/;
  const OFFICE_FACT = 'Text inside images and charts is not read, and the reading order may differ from the file.';

  let shown = $state<Shown | null>(null);
  let error = $state('');
  const cited = $derived(citedUnit(shown?.units ?? [], at));

  async function fileText(id: string): Promise<Shown> {
    const [text, file] = await Promise.all([
      api<{ title: string; units: Unit[] }>('GET', `/api/sources/${id}/text`),
      api<SourceFile>('GET', `/api/sources/${id}`),
    ]);
    const facts = OFFICE.test(file.type) ? [OFFICE_FACT] : [];
    return { ...text, facts, download: `/api/sources/${id}/original` };
  }
  async function noteText(id: string, version: string): Promise<Shown> {
    const note = await api<NoteVersion>('GET', `/api/notes/${id}/versions/${version}`);
    const saved = `Saved ${new Date(note.created).toLocaleString()}.`;
    const newer = note.newer ? 'A newer version of this note exists.' : 'This is the current version.';
    return { title: note.title, units: note.units, facts: [saved, newer], download: null };
  }
  async function load() {
    const note = query.get('note');
    try {
      shown = note
        ? await noteText(encodeURIComponent(note), encodeURIComponent(query.get('version') ?? ''))
        : await fileText(encodeURIComponent(query.get('file') ?? ''));
    } catch (e) {
      error = message(e);
    }
  }
  /** A section is named by its heading; its paragraphs are not numbered here. */
  function unitName(unit: Unit): string {
    return 'heading' in unit.location ? (unit.location.heading ?? '') : locationName(unit.location);
  }
  const reveal = (node: HTMLElement) => {
    node.scrollIntoView();
  };
  void load();
</script>

{#if error}
  <p class="error" role="alert">{error}</p>
{:else if shown}
  <h1>{shown.title}</h1>
  {#each shown.facts as fact (fact)}<p class="secondary">{fact}</p>{/each}
  {#if shown.download}<p><a href={shown.download} download>Download</a></p>{/if}
  {#each shown.units as unit, i (i)}
    <section class="unit" aria-current={i === cited ? 'location' : undefined} {@attach i === cited ? reveal : null}>
      <div class="secondary">{i === cited && at ? `Cited here: ${locationName(at)}` : unitName(unit)}</div>
      <p class="prose">{unit.text}</p>
    </section>
  {/each}
{/if}
