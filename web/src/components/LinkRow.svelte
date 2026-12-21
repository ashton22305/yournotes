<script lang="ts">
  import { api, message, type SourceFile } from '../lib/api';

  let { file, changed }: { file: SourceFile; changed: () => Promise<unknown> } = $props();
  let note = $state('');
  let error = $state('');
  let fetching = $state(false);
  /** A new copy can be asked for once the last one has been read, or could not be. */
  const settled = $derived(file.status === 'ready' || file.status === 'failed');

  async function refresh(link: string) {
    [note, error, fetching] = ['', '', true];
    try {
      const latest = await api<SourceFile>('POST', `/api/links/${link}/refresh`);
      if (latest.id === file.id) note = 'No change since it was saved.';
      await changed();
    } catch (e) {
      error = message(e);
    }
    fetching = false;
  }
</script>

{#if file.link}
  {@const link = file.link}
  <a class="secondary" href={link.url} target="_blank" rel="noopener noreferrer">Original page</a>
  <button disabled={!settled || fetching} onclick={() => refresh(link.id)}>Refresh</button>
  {#if fetching}<span class="secondary" role="status">Fetching</span>{/if}
  {#if note}<span class="secondary" role="status">{note}</span>{/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if link.error}<p class="error">The last refresh failed: {link.error}</p>{/if}
{/if}
