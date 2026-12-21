<script lang="ts">
  import type { Question } from '../lib/quizzes.svelte';
  import CitationLink from './CitationLink.svelte';

  let { question, busy, check }: { question: Question; busy: boolean; check: (choice: number) => void } = $props();
  let chosen = $state<number | null>(null);
  const marks = {
    changed: 'A note or link this question came from has changed since it was made.',
    deleted: 'A file or note this question came from has been deleted.',
  };
  const answer = $derived(question.answer);

  function note(option: number): string {
    if (!answer) return '';
    if (option === answer.correct) return option === answer.choice ? 'Your answer, correct' : 'Correct answer';
    return option === answer.choice ? 'Your answer, wrong' : '';
  }
  function submit(event: Event) {
    event.preventDefault();
    if (chosen !== null) check(chosen);
  }
</script>

<form onsubmit={submit}>
  <fieldset disabled={!!answer}>
    <legend>{question.number}. {question.text}</legend>
    {#each question.options as option, i (i)}
      <label class="choice">
        <input
          type="radio"
          name={question.id}
          checked={(answer?.choice ?? chosen) === i}
          onchange={() => (chosen = i)}
        />
        <span>
          {option}
          {#if note(i)}<strong class="secondary">{note(i)}</strong>{/if}
        </span>
      </label>
    {/each}
  </fieldset>
  {#if question.mark}<p class="secondary">{marks[question.mark]}</p>{/if}
  {#if answer}
    <p>
      {answer.choice === answer.correct ? 'Correct.' : 'Not right.'}
      {#each answer.citations as c (c.number)}<CitationLink citation={c} />{/each}
    </p>
  {:else}
    <button disabled={chosen === null || busy}>Check answer</button>
  {/if}
</form>
