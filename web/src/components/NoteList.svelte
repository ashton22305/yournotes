<script lang="ts">
  import type { Notes } from '../lib/notes.svelte';

  let { notes, opened }: { notes: Notes; opened: () => void } = $props();
  const states = { processing: 'Reading', ready: 'Ready', failed: '' };

  async function edit(id: string) {
    await notes.open(id);
    if (notes.draft) opened();
  }
  function create() {
    notes.create();
    if (notes.draft) opened();
  }
</script>

<h2>Notes</h2>
<button onclick={create}>New note</button>
{#if notes.listError}<p class="error" role="alert">{notes.listError}</p>{/if}
<ul class="list">
  {#each notes.list as n (n.id)}
    <li>
      {n.title}
      <br />
      {#if n.status === 'failed'}
        <span class="error">{n.error}</span>
      {:else}
        <span class="secondary">{states[n.status]}</span>
      {/if}
      <div class="row">
        <button onclick={() => edit(n.id)}>Edit</button>
        <button onclick={() => notes.remove(n)}>Delete</button>
      </div>
    </li>
  {:else}
    <li class="secondary">No notes yet.</li>
  {/each}
</ul>
