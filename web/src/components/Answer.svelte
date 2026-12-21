<script lang="ts">
  import type { Message } from '../lib/api';
  import { locationName } from '../lib/location';
  import CitationLink from './CitationLink.svelte';

  let { answer }: { answer: Message } = $props();
  const cited = (n: number) => answer.citations.filter((c) => c.number === n);
</script>

{#if answer.outcome === 'not_in_material'}
  <p>Your material doesn't cover this.</p>
{:else}
  {#if answer.outcome === 'partial'}<p>Your material only covers part of this.</p>{/if}
  {#if answer.incomplete}<p>Some of the answer couldn't be verified and was left out.</p>{/if}
  {#each answer.claims as claim (claim.id)}
    <p>
      {claim.text}
      {#each claim.citations.flatMap(cited) as c (c.number)}
        <CitationLink citation={c} />
      {/each}
    </p>
    {#if claim.kind === 'derived'}
      <details>
        <summary>Worked out from your material</summary>
        <ol>
          {#each claim.steps as step, i (i)}<li>{step}</li>{/each}
        </ol>
      </details>
    {/if}
  {/each}
{/if}
{#if answer.unread?.length}
  <p class="secondary">
    The model was not shown the pictures of {answer.unread
      .map((u) => `${u.title}, ${locationName(u.location)}`)
      .join('; ')}.
  </p>
{/if}
