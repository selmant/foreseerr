/** The most rows the server lists at once. */
const PAGE_SIZE = 1000;

/** The server refuses request bodies over 100 kB; this leaves some room. */
const MAX_BATCH_BYTES = 90 * 1024;

/** Every correction, read page by page. */
export const allCorrections = async <T>(
  fetchPage: (
    take: number,
    skip: number
  ) => Promise<{ results: T[]; total: number }>
): Promise<T[]> => {
  const corrections: T[] = [];
  for (;;) {
    const { results, total } = await fetchPage(PAGE_SIZE, corrections.length);
    corrections.push(...results);
    if (!results.length || corrections.length >= total) {
      return corrections;
    }
  }
};

/** The corrections of an exported file, in batches the server accepts. */
export const correctionBatches = (corrections: unknown[]): unknown[][] => {
  const encoder = new TextEncoder();
  const batches: unknown[][] = [];
  let size = Infinity;
  for (const correction of corrections) {
    // One more for the comma between two rows.
    const bytes = encoder.encode(JSON.stringify(correction)).length + 1;
    if (size + bytes > MAX_BATCH_BYTES) {
      batches.push([]);
      size = 0;
    }
    batches[batches.length - 1].push(correction);
    size += bytes;
  }
  return batches;
};
