<script lang="ts">
  import { api, message, type Account, type Model, type ModelInput, type Models } from '../lib/api';
  import ModelForm from './ModelForm.svelte';

  let me = $state<Account | null>(null);
  let data = $state<Models | null>(null);
  let editing = $state<Model | 'new' | null>(null);
  let error = $state('');
  let suggested = $state<Models['shared']>(null);

  async function run(work: () => Promise<unknown>) {
    error = '';
    try {
      await work();
    } catch (e) {
      error = message(e);
    }
  }
  const load = async () => {
    me = await api('GET', '/api/auth/me');
    data = await api('GET', '/api/endpoints');
    suggested = (await api<{ default_model: Models['shared'] }>('GET', '/api/settings')).default_model;
  };
  const choose = (choice: string) =>
    run(async () => {
      await api('PUT', '/api/endpoints/choice', { choice });
      await load();
    });
  async function save(input: ModelInput) {
    if (editing === 'new') await api('POST', '/api/endpoints', input);
    else await api('PATCH', `/api/endpoints/${(editing as Model).id}`, input);
    editing = null;
    await load();
  }
  function remove(m: Model) {
    if (confirm(`Delete "${m.name}"?`))
      void run(async () => {
        await api('DELETE', `/api/endpoints/${m.id}`);
        await load();
      });
  }
  const signOut = () =>
    run(async () => {
      await api('POST', '/api/auth/logout');
      location.assign('/signin');
    });
  void run(load);
</script>

<h1>Settings</h1>
{#if error}<p class="error" role="alert">{error}</p>{/if}
{#if data && me}
  <fieldset>
    <legend>Model</legend>
    <label class="choice">
      <input
        type="radio"
        name="model"
        checked={data.choice === 'shared'}
        disabled={!data.shared}
        onchange={() => choose('shared')}
      />
      <span>
        Shared model{data.shared ? ` (${data.shared.name})` : ', not set up yet'}
        <br /><span class="secondary">Questions and passages from your files are sent to it.</span>
      </span>
    </label>
    {#each data.models as m (m.id)}
      <div class="row">
        <label class="choice grow">
          <input type="radio" name="model" checked={data.choice === m.id} onchange={() => choose(m.id)} />
          <span>{m.name}<br /><span class="secondary">{m.model} at {m.base_url}</span></span>
        </label>
        <button onclick={() => (editing = m)}>Edit</button>
        <button onclick={() => remove(m)}>Delete</button>
      </div>
    {/each}
  </fieldset>
  {#if editing === null}
    <button onclick={() => (editing = 'new')}>Add model</button>
  {:else}
    {#key editing}
      <h2>{editing === 'new' ? 'Add model' : 'Edit model'}</h2>
      <ModelForm
        model={editing === 'new' ? suggested : editing}
        simple={editing === 'new'}
        notice="Questions and passages from your files are sent to this model."
        {save}
        cancel={() => (editing = null)}
      />
    {/key}
  {/if}
  <h2>Account</h2>
  <p>{me.email}</p>
  <button onclick={signOut}>Sign out</button>
{/if}
