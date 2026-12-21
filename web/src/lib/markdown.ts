// Just enough Markdown for a preview. It yields plain strings, never HTML.

type Block =
  | { kind: 'heading'; text: string }
  | { kind: 'paragraph'; text: string }
  | { kind: 'list'; ordered: boolean; items: string[] };

type Line =
  { kind: 'blank' } | { kind: 'heading' | 'text'; text: string } | { kind: 'item'; ordered: boolean; text: string };

function classify(line: string): Line {
  if (!line.trim()) return { kind: 'blank' };
  const heading = /^#+ (.*)$/.exec(line);
  if (heading) return { kind: 'heading', text: heading[1] };
  const item = /^\s*([-*+]|\d+[.)]) (.*)$/.exec(line);
  if (!item) return { kind: 'text', text: line };
  return { kind: 'item', ordered: /\d/.test(item[1]), text: item[2] };
}

function addItem(blocks: Block[], open: Block | undefined, ordered: boolean, text: string) {
  if (open?.kind === 'list' && open.ordered === ordered) open.items.push(text);
  else blocks.push({ kind: 'list', ordered, items: [text] });
}

/** A line of text carries on the paragraph or list item above it, or starts a paragraph. */
function addText(blocks: Block[], open: Block | undefined, text: string) {
  if (open?.kind === 'paragraph') open.text += `\n${text}`;
  else if (open?.kind === 'list') open.items.push(`${open.items.pop() ?? ''}\n${text}`);
  else blocks.push({ kind: 'paragraph', text });
}

export function markdownBlocks(source: string): Block[] {
  const blocks: Block[] = [];
  let joined = false;
  for (const raw of source.split('\n')) {
    const line = classify(raw);
    const open = joined ? blocks[blocks.length - 1] : undefined;
    if (line.kind === 'item') addItem(blocks, open, line.ordered, line.text);
    if (line.kind === 'text') addText(blocks, open, line.text);
    if (line.kind === 'heading') blocks.push({ kind: 'heading', text: line.text });
    joined = line.kind === 'item' || line.kind === 'text';
  }
  return blocks;
}
