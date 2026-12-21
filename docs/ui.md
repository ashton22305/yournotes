# UI rules

Simple and quiet. It should look like a tool someone made on purpose: closer to a well-set document
than to a landing page. When in doubt, remove it.

## Screens (there are only five)

1. **Sign in.** A button that goes to the sign-in provider. Product name in plain text, no tagline.
2. **Notebooks.** A list of names and dates, and one way to make another.
3. **Notebook.** Files and notes on the left, conversation on the right; an open note takes the
   conversation's place. On a phone, two plain tabs.
4. **Settings.** Which model you use, your own models, sign out. Passwords are handled by the sign-in provider.
5. **Viewer.** The text read from a file, or a note as a citation used it, at the cited place.

Admins also have **Admin**: a plain list of people with their status and storage, one way to add
another, and the shared model.

There is no landing page, dashboard, onboarding tour or welcome hero. New users are on the shared
model, so the question box works from the first sign-in. With no usable model, it is replaced by one
sentence and a link to Settings.

## Settings: models

- One choice: the shared model or one of your own. Under the shared one, say that questions and
  passages from your files are sent to it.
- The shared model's limits are not shown. Only if one is reached, say when it can be used again.
- Adding a model says, once, above the save button: "Questions and passages from your files are sent
  to this model." Saving is the consent; there is no checkbox.
- A model on your own computer is not `localhost` from inside yournotes. When a URL points at
  `localhost` or `127.0.0.1`, say: "From yournotes, your computer is host.docker.internal. Your
  admin must allow that address for you." Do not suggest other workarounds.
- Saving after changing the URL asks for the key again when one was stored.
- The form has two plain checkboxes, "Reads images" and "Reasoning model", because what a model can
  do is stated, not detected. A checkbox to remove the stored key sits beside the key field.
- The form sets no limits of its own: it has no maximum lengths or sizes. The service refuses a
  value that is out of range and says what the range is.

## Files

- Each file shows its name, label and state in words: "Uploading", "Waiting", "Reading",
  "Ready", or its error text. A failed file offers "Delete"; uploading the same file again
  replaces it.
- While a file is "Reading", the line adds how far it has got: "Reading, 12 of 40".
- A file that is ready or waiting can be renamed and given a label, and any file can be deleted.
  Naming asks in the browser's own prompt, and deleting in its own confirmation.
- Notebooks offer Rename and Delete beside each name in the list, in the same way.

## Links

- Beside "Add file", one box for a web address and "Add link". While it is fetched, "Fetching".
- A link sits in the file list as its latest saved copy, with "Original page" and "Refresh". A web
  page opens as its saved text; a linked file opens like an upload.
- When a refresh finds nothing new, say "No change since it was saved." When a new copy could not be
  read, the earlier one stays, with "The last refresh failed:" and the reason.
- A citation opens the copy it used, which says when it was saved and whether a newer copy exists.

## Never

- Gradients, glows, glass, drop shadows, decorative blobs or illustrations
- Emoji, sparkle or robot icons, the words "AI-powered", "magic", "supercharge", "unlock", "seamless"
- Cards inside cards, pill badges, stat tiles, icon-above-heading feature blocks
- Chat bubbles, avatars, fake typing, shimmer skeletons, entrance animation
- Exclamation marks, cheerleading, apologies ("Oops"), explanatory subtitles under every heading
- Suggested prompts, marketing copy, placeholder features, disabled "coming soon" controls
- Component libraries, icon packs, CSS frameworks, web fonts

## Visual

- System font stack. 16px body, 14px secondary, at most one larger heading per screen. Weights 400
  and 600 only.
- Neutral background and text, hairline dividers, **one** restrained accent for links, focus and the
  primary button. One error color. Light and dark through `prefers-color-scheme`, from one set of
  tokens.
- Spacing on a 4px scale. Corner radius 4px at most. Left-aligned. Reading column about 68ch.
- Everything is a real `button`, `a`, `label`, `input` or `dialog`, with visible focus and AA
  contrast. 44px touch targets on phones. No horizontal scrolling at 320px.

## Answers are the product

- The question is a short bold line. The answer is plain paragraphs beneath it, one per claim.
- Each claim ends in citation links that name the file and location ("Lecture 4.pdf, page 12").
  A PDF opens at that page; other types open the viewer at the cited place. A citation to a deleted file keeps its name and location, without a link.
- A derived claim carries the words "Worked out from your material" and its steps in a `details`.
- `not_in_material`: "Your material doesn't cover this." in normal text. It is not an error.
- `partial`: one line before the claims: "Your material only covers part of this."
- `incomplete`: one line, separate from `partial`: "Some of the answer couldn't be verified and was
  left out." Both lines can appear.
- Files that are not ready are left out of the answer without a word.
- `Unverified` error: "Couldn't produce an answer I could verify." with "Ask again".
  It is never shown as `not_in_material`.
- While working, one changing line of text: "Searching your files", "Reading 6 passages",
  "Checking 4 claims", and, if some fail checking, "Rechecking 2 claims". No spinner is needed.
- A follow-up question is sent with the earlier messages of its conversation, so "what about the
  second one?" makes sense to the model. The conversation title is the first question until it is
  renamed.
- Errors say what happened and what to do, next to what failed, and keep what the user typed.

## Copy

Sentence case. Verbs on buttons: "Sign in", "Add file", "New notebook", "Ask", "Delete". Say
"file", "model" and "notebook"; never "source", "endpoint", "ingest", "chunk", "job" or "embedding".
Model output and file names are always rendered as text, never as HTML.

## Pages and the CSP

Pages are static Astro files under a strict Content Security Policy: no inline scripts or styles,
no `style=""` or `on*=""` attributes, and no `client:*` islands (they emit inline scripts). A page
mounts its Svelte component from a processed `<script>`:

```astro
<div id="app"></div>
<script>
  import { mount } from 'svelte';
  import Notebook from '../components/Notebook.svelte';
  mount(Notebook, { target: document.getElementById('app')! });
</script>
```

The build should fail if any built page breaks these rules.
