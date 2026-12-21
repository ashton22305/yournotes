<script lang="ts">
  import type { Citation } from '../lib/api';
  import { citationHref, locationName } from '../lib/location';

  let { citation }: { citation: Citation } = $props();
  const href = $derived(citationHref(citation));
</script>

<span class="cite">
  {#if href}
    <a {href} target="_blank" rel="noopener">{citation.title}, {locationName(citation.location)}</a>
  {:else}
    {citation.title}, {locationName(citation.location)}
  {/if}
  {#if citation.picture}(read from a picture){/if}
</span>
