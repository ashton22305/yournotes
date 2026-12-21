<script lang="ts">
  import type { Quizzes } from '../lib/quizzes.svelte';

  type Item = { id: string; title: string };
  let {
    quizzes,
    files,
    notes,
    questions,
  }: {
    quizzes: Quizzes;
    /** Those that are ready. */
    files: Item[];
    notes: Item[];
    questions: { default: number; max: number };
  } = $props();

  // Everything is ticked to begin with, so what is remembered is what was unticked.
  let unticked = $state<string[]>([]);
  let count = $state<number>();
  const ticked = (items: Item[]) => items.map((i) => i.id).filter((id) => !unticked.includes(id));
  const none = $derived(ticked(files).length + ticked(notes).length === 0);

  function toggle(id: string) {
    unticked = unticked.includes(id) ? unticked.filter((x) => x !== id) : [...unticked, id];
  }
  function submit(event: Event) {
    event.preventDefault();
    void quizzes.make({ count: count ?? questions.default, files: ticked(files), notes: ticked(notes) });
  }
</script>

<h2>New quiz</h2>
<form onsubmit={submit}>
  <fieldset>
    <legend>Make it from</legend>
    {#each [...files, ...notes] as item (item.id)}
      <label class="choice">
        <input type="checkbox" checked={!unticked.includes(item.id)} onchange={() => toggle(item.id)} />
        {item.title}
      </label>
    {:else}
      <p class="secondary">Add a file or a note and wait for it to be ready.</p>
    {/each}
  </fieldset>
  <label>
    Questions
    <input
      type="number"
      min="1"
      max={questions.max}
      required
      value={count ?? questions.default}
      oninput={(e) => (count = e.currentTarget.valueAsNumber)}
    />
  </label>
  <button class="primary" disabled={none || quizzes.busy}>Make quiz</button>
</form>
