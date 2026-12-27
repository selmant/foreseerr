import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { allCorrections, correctionBatches } from './corrections';

const rows = (count: number) =>
  Array.from({ length: count }, (_, id) => ({
    id,
    srcNs: 'anilist',
    srcId: String(id),
    tmdbId: id + 1,
    tmdbType: 'tv',
    // Three bytes a character.
    title: '進撃の巨人'.repeat(10),
  }));

describe('Mapping corrections', () => {
  it('exports more than one page', async () => {
    const stored = rows(2300);
    const exported = await allCorrections((take, skip) =>
      Promise.resolve({
        results: stored.slice(skip, skip + take),
        total: stored.length,
      })
    );
    assert.deepEqual(exported, stored);
  });

  it('stops when rows are removed while it reads', async () => {
    const stored = rows(3);
    const exported = await allCorrections((_, skip) =>
      Promise.resolve({ results: stored.slice(skip), total: 5 })
    );
    assert.deepEqual(exported, stored);
  });

  it('imports in requests the server accepts', () => {
    const corrections = rows(2000);
    const batches = correctionBatches(corrections);
    assert.deepEqual(batches.flat(), corrections);
    assert.ok(batches.length > 1);
    for (const batch of batches) {
      const body = JSON.stringify({ corrections: batch });
      assert.ok(new TextEncoder().encode(body).length <= 100 * 1024);
    }
  });

  it('sends nothing for an empty file', () => {
    assert.deepEqual(correctionBatches([]), []);
  });
});
