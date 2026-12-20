<script lang="ts">
  import { tick, untrack } from 'svelte';
  import { message, type Model, type ModelInput } from '../lib/api';

  let {
    model,
    simple = false,
    notice,
    save,
    cancel,
  }: {
    model: Partial<Model> | null;
    /** Only the key is asked for; the rest is shown folded away, already filled in. */
    simple?: boolean;
    notice: string;
    save: (input: ModelInput) => Promise<void>;
    cancel: () => void;
  } = $props();

  // A form edits a copy taken when it opens.
  const start = untrack(() => model);
  let name = $state(start?.name ?? '');
  let baseUrl = $state(start?.base_url ?? '');
  let modelName = $state(start?.model ?? '');
  let context = $state<number | null>(start?.context_size ?? null);
  let vision = $state(start?.capabilities?.vision ?? false);
  let reasoning = $state(start?.capabilities?.reasoning ?? false);
  let key = $state('');
  let removeKey = $state(false);
  let error = $state('');
  let saving = $state(false);
  let form: HTMLFormElement;
  let open = $state(!untrack(() => simple));

  const local = $derived(/\/\/(localhost|127\.0\.0\.1)([:/]|$)/i.test(baseUrl));
  const needsKey = $derived(!!start?.has_key && !removeKey && baseUrl !== start.base_url);

  /** Whether every field is right. If one is not, shows the person, even when it is folded away. */
  async function allValid(): Promise<boolean> {
    if (form.checkValidity()) return true;
    open = true;
    await tick();
    form.reportValidity();
    return false;
  }

  const input = (): ModelInput => ({
    name,
    base_url: baseUrl,
    model: modelName,
    context_size: Number(context),
    vision,
    reasoning,
    // An empty key means none; leaving it out keeps the stored one.
    ...(removeKey ? { key: '' } : key ? { key } : {}),
    ...(start?.revision ? { revision: start.revision } : {}),
  });

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!(await allValid())) return;
    saving = true;
    error = '';
    try {
      await save(input());
    } catch (e) {
      error = message(e);
    }
    saving = false;
  }
</script>

<form bind:this={form} onsubmit={submit} novalidate>
  <details bind:open>
    <summary>{simple ? 'Model and provider' : 'Details'}</summary>
    <label>Name <input bind:value={name} required /></label>
    <label>URL <input bind:value={baseUrl} required type="url" placeholder="https://api.example.com/v1" /></label>
    {#if local}
      <p>From yournotes, your computer is host.docker.internal. Your admin must allow that address for you.</p>
    {/if}
    <label>Model <input bind:value={modelName} required /></label>
    <label>Context size in tokens <input type="number" bind:value={context} required /></label>
    <label class="row"><input type="checkbox" bind:checked={vision} /> Reads images</label>
    <label class="row"><input type="checkbox" bind:checked={reasoning} /> Reasoning model</label>
  </details>
  <label>
    Key
    <input type="password" bind:value={key} required={needsKey || simple} disabled={removeKey} autocomplete="off" />
    {#if start?.has_key}<span class="secondary">Leave empty to keep the stored key.</span>{/if}
  </label>
  {#if start?.has_key}
    <label class="row"><input type="checkbox" bind:checked={removeKey} /> Remove the stored key</label>
  {/if}
  <p>{notice}</p>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  <div class="row">
    <button class="primary" disabled={saving}>{saving ? 'Checking the model…' : 'Save'}</button>
    <button type="button" onclick={cancel}>Cancel</button>
  </div>
</form>
