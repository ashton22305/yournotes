<script lang="ts">
  import { api, message } from '../lib/api';

  let { notebook, changed }: { notebook: string; changed: () => Promise<unknown> } = $props();
  let url = $state('');
  let error = $state('');
  let fetching = $state(false);

  async function add(event: Event) {
    event.preventDefault();
    error = '';
    fetching = true;
    try {
      await api('POST', `/api/notebooks/${notebook}/links`, { url });
      url = '';
      await changed();
    } catch (e) {
      error = message(e);
    }
    fetching = false;
  }
</script>

<form onsubmit={add}>
  <label>Link to a page or file <input type="url" bind:value={url} required placeholder="https://" /></label>
  <button disabled={fetching}>Add link</button>
  {#if fetching}<span class="secondary" role="status">Fetching</span>{/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
</form>
