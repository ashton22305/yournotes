<script lang="ts">
  import type { Notes } from '../lib/notes.svelte';
  import Preview from './Preview.svelte';

  let { notes }: { notes: Notes } = $props();

  function submit(event: SubmitEvent) {
    event.preventDefault();
    void notes.save();
  }
  function warn(event: BeforeUnloadEvent) {
    if (notes.dirty) event.preventDefault();
  }
</script>

<svelte:window onbeforeunload={warn} />

{#if notes.draft}
  <form onsubmit={submit}>
    <label>Title <input bind:value={notes.draft.title} required /></label>
    <label>Text <textarea class="note-text" bind:value={notes.draft.body}></textarea></label>
    <div class="row">
      <button class="primary" disabled={notes.saving}>Save</button>
      <button type="button" onclick={() => notes.close()}>Close</button>
      <span class="secondary" role="status">
        {#if notes.saving}Saving{:else if notes.dirty}Unsaved changes{:else if notes.draft.id}Saved{/if}
      </span>
    </div>
    {#if notes.saveError}<p class="error" role="alert">{notes.saveError}</p>{/if}
  </form>
  <h2>Preview</h2>
  <Preview text={notes.draft.body} />
{/if}
