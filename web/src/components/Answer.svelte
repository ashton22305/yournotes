<script lang="ts">
  import type { Message } from '../lib/api';

  let { answer }: { answer: Message } = $props();
  const cited = (n: number) => answer.citations.find((c) => c.number === n)!;
</script>

{#if answer.outcome === 'not_in_material'}
  <p>Your material doesn't cover this.</p>
{:else}
  {#if answer.outcome === 'partial'}<p>Your material only covers part of this.</p>{/if}
  {#if answer.incomplete}<p>Some of the answer couldn't be verified and was left out.</p>{/if}
  {#each answer.claims as claim (claim.id)}
    <p>
      {claim.text}
      {#each claim.citations.map(cited) as c (c.number)}
        <span class="cite">
          {#if c.file}
            <a href={`/api/sources/${c.file}/original#page=${c.location.page}`} target="_blank" rel="noopener"
              >{c.title}, page {c.location.page}</a
            >
          {:else}
            {c.title}, page {c.location.page}
          {/if}
        </span>
      {/each}
    </p>
    {#if claim.kind === 'derived'}
      <details>
        <summary>Worked out from your material</summary>
        <ol>
          {#each claim.steps as step}<li>{step}</li>{/each}
        </ol>
      </details>
    {/if}
  {/each}
{/if}
{#if answer.files_not_ready.length}
  <p class="secondary">Not ready yet, so not used: {answer.files_not_ready.join(', ')}.</p>
{/if}
