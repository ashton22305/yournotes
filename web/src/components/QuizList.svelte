<script lang="ts">
  import type { Quiz, Quizzes } from '../lib/quizzes.svelte';

  /** `leave` puts away whatever else is on screen, and says whether it could. */
  let { quizzes, leave }: { quizzes: Quizzes; leave: () => boolean } = $props();

  function create() {
    if (leave()) quizzes.compose();
  }
  function open(id: string) {
    if (leave()) void quizzes.open(id);
  }
  function state(q: Quiz): string {
    if (q.status === 'processing') return 'Being made';
    return `${q.questions} ${q.questions === 1 ? 'question' : 'questions'}`;
  }
</script>

<h2>Quizzes</h2>
<button onclick={create}>New quiz</button>
{#if quizzes.error && !quizzes.view}<p class="error" role="alert">{quizzes.error}</p>{/if}
<ul class="list">
  {#each quizzes.list as q (q.id)}
    <li>
      {q.title}
      <br />
      {#if q.status === 'failed'}
        <span class="error">{q.error}</span>
      {:else}
        <span class="secondary">{state(q)}</span>
      {/if}
      <div class="row">
        <button onclick={() => open(q.id)}>Open</button>
        <button onclick={() => quizzes.remove(q)}>Delete</button>
      </div>
    </li>
  {:else}
    <li class="secondary">No quizzes yet.</li>
  {/each}
</ul>
