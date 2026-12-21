/**
 * Loads that may overlap: a reply to an earlier request than the one already shown is dropped,
 * so a slow poll cannot bring back what has since been deleted.
 */
export function latest<T>(load: () => Promise<T>, show: (value: T) => void): () => Promise<void> {
  let started = 0;
  let shown = 0;
  return async () => {
    const mine = ++started;
    const value = await load();
    if (mine < shown) return;
    shown = mine;
    show(value);
  };
}
