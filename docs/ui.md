# UI rules

Simple and quiet. It should look like a tool someone made on purpose: closer to a well-set document
than to a landing page. When in doubt, remove it.

## Screens (there are only four)

1. **Sign in / accept invite.** A small form. Product name in plain text, no tagline.
2. **Notebooks.** A list of names and dates, and one way to make another.
3. **Notebook.** Files on the left, conversation on the right. On a phone, two plain tabs.
4. **Settings.** Your models (endpoints), change password, sign out.

There is no landing page, dashboard, onboarding tour or welcome hero. With no model configured, the
question box is replaced by one sentence and a link to Settings.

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
- Each claim ends in numbered citation links. Opening one shows the exact quote, file and page, with
  "Open page 12" to the original.
- A derived claim carries the words "Worked out from your material" and its steps in a `details`.
- `not_in_material`: "Your material doesn't cover this." in normal text. It is not an error.
- `partial`: one line before the claims: "Your material only covers part of this."
- `keyword_only`: one secondary line: "Search was limited, so this may have missed something."
- While working, one changing line of text: "Searching your files", "Reading 6 passages",
  "Checking 4 claims". No spinner is needed.
- Errors say what happened and what to do, next to what failed, and keep what the user typed.

## Copy

Sentence case. Verbs on buttons: "Sign in", "Add file", "New notebook", "Ask", "Delete". Say
"file", "model" and "notebook"; never "source", "endpoint", "ingest", "chunk", "job" or "embedding".
Model output and file names are always rendered as text, never as HTML.
