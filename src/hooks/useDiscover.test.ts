import assert from 'node:assert/strict';
import { it } from 'node:test';
import { uniqueDiscoverTitles } from './useDiscover';

it('keeps a movie and show with the same TMDB ID across pages', () => {
  const show = { mediaType: 'tv', id: 1402 };
  const movie = { mediaType: 'movie', id: 1402 };
  assert.deepEqual(
    uniqueDiscoverTitles([
      { page: 1, results: [show] },
      { page: 2, results: [movie, { ...show }] },
    ]),
    [show, movie]
  );
});
