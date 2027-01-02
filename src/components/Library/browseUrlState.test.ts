import {
  browseStateFromParams,
  libraryBrowseApiPath,
  libraryBrowsePath,
} from '@app/components/Library/browseUrlState';
import {
  countActiveLibraryBrowseFilters,
  toggleLibraryBrowseValue,
} from '@shared/lib/libraryBrowseQuery';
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

  it('keeps the chosen languages', () => {
    const query = 'audioLanguage=jpn&audioLanguage=tur';
    const state = browseStateFromParams(new URLSearchParams(query));
    assert.deepEqual(state.audioLanguage, ['jpn', 'tur']);
    assert.equal(
      countActiveLibraryBrowseFilters(state, (code) => code),
      2
    );
    assert.equal(libraryBrowsePath(state), `/library/browse?${query}`);
    assert.equal(
      libraryBrowseApiPath(state),
      `/api/v1/library/browse?${query}&take=24&skip=0`
    );
    const one = toggleLibraryBrowseValue(state.audioLanguage, 'jpn');
    assert.deepEqual(one, ['tur']);
    assert.equal(toggleLibraryBrowseValue(one, 'tur'), undefined);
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
