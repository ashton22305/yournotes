<script lang="ts">
  import type { Attempt, Quizzes } from '../lib/quizzes.svelte';
  import QuizForm from './QuizForm.svelte';
  import QuizQuestion from './QuizQuestion.svelte';

  type Item = { id: string; title: string };
  let {
    quizzes,
    files,
    notes,
    questions,
  }: { quizzes: Quizzes; files: Item[]; notes: Item[]; questions: { default: number; max: number } } = $props();

  const view = $derived(quizzes.view);
  /** From the list, which is kept up to date while the quiz is being made. */
  const quiz = $derived(view?.name === 'quiz' ? quizzes.list.find((q) => q.id === view.id) : undefined);

  function score(attempt: Attempt): string {
    const answers = attempt.questions.flatMap((q) => q.answer ?? []);
    const correct = answers.filter((a) => a.choice === a.correct).length;
    return `${correct} correct, ${answers.length} of ${attempt.questions.length} answered`;
  }
  const when = (at: string) => new Date(at).toLocaleString();
</script>

<button onclick={() => quizzes.close()}>Close quiz</button>
{#if quizzes.error}<p class="error" role="alert">{quizzes.error}</p>{/if}
{#if view?.name === 'new'}
  <QuizForm {quizzes} {files} {notes} {questions} />
{:else if view?.name === 'attempt'}
  <h2>{view.attempt.title}</h2>
  <p class="secondary">Written by the model from your material.</p>
  {#each view.attempt.questions as q (q.id)}
    <QuizQuestion question={q} busy={quizzes.busy} check={(c: number) => quizzes.answer(view.attempt, q.id, c)} />
  {/each}
  <p role="status">{score(view.attempt)}</p>
  <button onclick={() => quizzes.open(view.attempt.quiz)}>Back to the quiz</button>
{:else if view && quiz}
  <h2>{quiz.title}</h2>
  {#if quiz.status === 'processing'}
    <p class="secondary" role="status">Making {quiz.requested} questions. You can leave this and come back.</p>
  {:else if quiz.status === 'failed'}
    <p class="error">{quiz.error}</p>
  {:else}
    {#if quiz.questions < quiz.requested}
      <p>Only {quiz.questions} of {quiz.requested} questions could be checked against your material.</p>
    {/if}
    <button class="primary" disabled={quizzes.busy} onclick={() => quizzes.start(quiz.id)}>Take the quiz</button>
    <h3>Past attempts</h3>
    <ul class="list">
      {#each view.attempts as a (a.id)}
        <li>
          {when(a.created)}: {a.correct} correct, {a.answered} of {quiz.questions} answered
          <button onclick={() => quizzes.review(a.id)}>Open attempt</button>
        </li>
      {:else}
        <li class="secondary">No attempts yet.</li>
      {/each}
    </ul>
  {/if}
{/if}
