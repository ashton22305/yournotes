<script lang="ts">
  import type { Message } from '../lib/api';
  import { citationHref, locationName } from '../lib/location';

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
        {@const href = citationHref(c)}
        <span class="cite">
          {#if href}
            <a {href} target="_blank" rel="noopener">{c.title}, {locationName(c.location)}</a>
          {:else}
            {c.title}, {locationName(c.location)}
          {/if}
        </span>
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
