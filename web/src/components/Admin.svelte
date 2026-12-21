<script lang="ts">
  import { api, message, type Account, type AccountRow, type ModelInput, type Models } from '../lib/api';
  import ModelForm from './ModelForm.svelte';

  let me = $state<Account | null>(null);
  let rows = $state<AccountRow[] | null>(null);
  let email = $state('');
  let added = $state<{ email: string; temporary_password: string } | null>(null);
  let error = $state('');
  /** One is being added: a second click must not add another. */
  let adding = $state(false);
  let shared = $state<Models['shared']>(null);
  let editing = $state(false);
  let suggested = $state<Models['shared']>(null);
  let deletionDays = $state<number | null>(null);

  const GB = 1024 ** 3;
  const size = (bytes: number) =>
    bytes >= GB ? `${(bytes / GB).toFixed(1)} GB` : `${Math.ceil(bytes / 1024 ** 2)} MB`;

  async function run(work: () => Promise<unknown>) {
    error = '';
    try {
      await work();
      rows = await api('GET', '/api/admin/accounts');
    } catch (e) {
      error = message(e);
    }
  }
  function add(event: SubmitEvent) {
    event.preventDefault();
    if (adding) return;
    adding = true;
    void run(async () => {
      added = await api('POST', '/api/admin/accounts', { email });
      email = '';
    }).then(() => (adding = false));
  }
  const patch = (row: AccountRow, body: unknown) => run(() => api('PATCH', `/api/admin/accounts/${row.id}`, body));
  function limit(row: AccountRow) {
    const next = Number(prompt('Storage limit in GB', String(row.storage_limit / GB)));
    if (Number.isFinite(next) && next > 0) void patch(row, { storage_limit: Math.round(next * GB) });
  }
  function remove(row: AccountRow) {
    if (confirm(`Delete ${row.email}? Their data is removed in ${deletionDays} days.`))
      void run(() => api('DELETE', `/api/admin/accounts/${row.id}`));
  }
  const loadShared = async () => (shared = (await api<Models>('GET', '/api/endpoints')).shared);
  async function saveShared(input: ModelInput) {
    await api('PUT', '/api/endpoints/shared', input);
    editing = false;
    await loadShared();
  }
  void run(async () => {
    me = await api('GET', '/api/auth/me');
    const settings = await api<{ deletion_days: number; default_model: Models['shared'] }>('GET', '/api/settings');
    deletionDays = settings.deletion_days;
    suggested = settings.default_model;
    await loadShared();
  });
</script>

<h1>Admin</h1>
<h2>Accounts</h2>
<form class="row" onsubmit={add}>
  <label class="grow">Email <input type="email" bind:value={email} required /></label>
  <button class="primary" disabled={adding}>Add person</button>
</form>
{#if added}
  <p role="status">
    Temporary password for {added.email}: <code>{added.temporary_password}</code><br />
    <span class="secondary">It is shown only now. They must change it when they first sign in.</span>
  </p>
{/if}
{#if error}<p class="error" role="alert">{error}</p>{/if}
{#if rows}
  <ul class="list">
    {#each rows as row (row.id)}
      <li>
        {row.email}
        <br />
        <span class="secondary">
          {row.status === 'active' ? 'Active' : 'Disabled'}, {size(row.storage_used)} of {size(row.storage_limit)}
        </span>
        <div class="row">
          <button onclick={() => limit(row)}>Storage limit</button>
          {#if row.id !== me?.id}
            <button onclick={() => patch(row, { enabled: row.status !== 'active' })}>
              {row.status === 'active' ? 'Disable' : 'Enable'}
            </button>
            <button onclick={() => remove(row)}>Delete</button>
          {/if}
        </div>
      </li>
    {/each}
  </ul>
{/if}

<h2>Shared model</h2>
{#if editing}
  <ModelForm
    model={shared ?? suggested}
    simple={!shared}
    notice="Questions and passages from the files of everyone using it are sent to this model."
    save={saveShared}
    cancel={() => (editing = false)}
  />
{:else}
  <p>
    {#if shared}{shared.name}<br /><span class="secondary">
        {shared.model}{shared.base_url ? ` at ${shared.base_url}` : ''}
      </span>{:else}Not set up yet.{/if}
  </p>
  {#if shared && !shared.base_url}
    <p class="secondary">To change it, sign out and sign in again.</p>
  {:else}
    <button onclick={() => (editing = true)}>{shared ? 'Change shared model' : 'Set shared model'}</button>
  {/if}
{/if}
