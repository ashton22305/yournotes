<script lang="ts">
  import { markdownBlocks } from '../lib/markdown';

  let { text }: { text: string } = $props();
  const blocks = $derived(markdownBlocks(text));
</script>

<div aria-label="Preview" role="region">
  {#each blocks as block, i (i)}
    {#if block.kind === 'heading'}
      <h3>{block.text}</h3>
    {:else if block.kind === 'paragraph'}
      <p class="prose">{block.text}</p>
    {:else}
      <svelte:element this={block.ordered ? 'ol' : 'ul'}>
        {#each block.items as item, j (j)}<li class="prose">{item}</li>{/each}
      </svelte:element>
    {/if}
  {/each}
</div>
