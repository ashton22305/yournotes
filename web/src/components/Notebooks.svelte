<script lang="ts">
  import { api, message, type Notebook } from '../lib/api';

  let notebooks = $state<Notebook[] | null>(null);
  let name = $state('');
  let error = $state('');
  /** One is being added: a second click must not add another. */
  let adding = $state(false);

  async function run(work: () => Promise<unknown>) {
    error = '';
    try {
      await work();
    } catch (e) {
      error = message(e);
    }
  }
  const load = () => run(async () => (notebooks = await api('GET', '/api/notebooks')));

  function add(event: SubmitEvent) {
    event.preventDefault();
    if (adding) return;
    adding = true;
    void run(async () => {
      const made = await api<Notebook>('POST', '/api/notebooks', { name });
      location.assign(`/notebook?id=${made.id}`);
    }).then(() => {
      // Once made, the button stays off until the new page has taken over from this one.
      if (error) adding = false;
    });
  }
  function rename(n: Notebook) {
    const next = prompt('Name', n.name);
    if (next)
      void run(async () => {
        await api('PATCH', `/api/notebooks/${n.id}`, { name: next });
        await load();
      });
  }
  function remove(n: Notebook) {
    if (confirm(`Delete "${n.name}" with its files, notes and conversations?`))
      void run(async () => {
        await api('DELETE', `/api/notebooks/${n.id}`);
        await load();
      });
  }
  void load();
</script>

<!-- Coming back to this page with Back shows it as it was left. -->
<svelte:window onpageshow={() => (adding = false)} />

<h1>Notebooks</h1>
<form class="row" onsubmit={add}>
  <label class="grow">Name <input bind:value={name} required /></label>
  <button class="primary" disabled={adding}>New notebook</button>
</form>
{#if error}<p class="error" role="alert">{error}</p>{/if}
{#if notebooks}
  <ul class="list">
    {#each notebooks as n (n.id)}
      <li class="row">
        <a class="grow" href={`/notebook?id=${n.id}`}>{n.name}</a>
        <span class="secondary">{new Date(n.created).toLocaleDateString()}</span>
        <button onclick={() => rename(n)}>Rename</button>
        <button onclick={() => remove(n)}>Delete</button>
      </li>
    {:else}
      <li class="secondary">No notebooks yet.</li>
    {/each}
  </ul>
{/if}
