import {
  browseStateFromParams,
  libraryBrowseApiPath,
  libraryBrowsePath,
} from '@app/components/Library/browseUrlState';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';

describe('Library browse URL state', () => {
  it('keeps a genre name with a comma whole', () => {
    const query = 'genre=War%2C+Politics&genre=Drama';
    const state = browseStateFromParams(new URLSearchParams(query));
    assert.deepEqual(state.genre, ['War, Politics', 'Drama']);
    assert.equal(libraryBrowsePath(state), `/library/browse?${query}`);
    assert.equal(
      libraryBrowseApiPath(state),
      '/api/v1/library/browse?genre=War%2C%20Politics&genre=Drama&take=24&skip=0'
    );
  });
  it('opens Recently Added using the default descending date-added browse query', () => {
    const state = browseStateFromParams(
      new URLSearchParams('sort=dateAdded&order=desc')
    );
    assert.equal(state.sort, 'dateAdded');
    assert.equal(state.order, 'desc');
    assert.equal(
      libraryBrowseApiPath(state),
      '/api/v1/library/browse?take=24&skip=0'
    );
  });
});
