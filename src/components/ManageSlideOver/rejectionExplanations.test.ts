import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { createIntl } from 'react-intl';
import { explainRejection, explainRejections } from './rejectionExplanations';

const intl = createIntl({ locale: 'en' });

describe('rejection explanations', () => {
  it('explains the common Sonarr 5 release reasons', () => {
    assert.equal(
      explainRejection(intl, 'release', 'blocklisted', 'Sonarr'),
      'Blocklisted: this release failed or was rejected before.'
    );
    assert.match(
      explainRejection(intl, 'release', 'multiSeason', 'Sonarr') ?? '',
      /Sonarr won't grab it on its own, but imports every season/
    );
    for (const code of [
      'fullSeasonNotAired',
      'beforeAirDate',
      'episodeNotMonitored',
      'qualityNotWanted',
      'belowMinimumSize',
      'diskCutoffMet',
    ]) {
      assert.ok(explainRejection(intl, 'release', code, 'Sonarr'), code);
    }
  });

  it("falls back to Sonarr's message", () => {
    assert.equal(
      explainRejection(intl, 'release', 'somethingNew', 'Sonarr'),
      undefined
    );
    assert.equal(
      explainRejection(intl, 'release', undefined, 'Sonarr'),
      undefined
    );
    assert.equal(
      explainRejection(intl, 'release', 'constructor', 'Sonarr'),
      undefined,
      'not an object key'
    );
    assert.deepEqual(
      explainRejections(
        intl,
        'release',
        [
          { message: 'Release is blocklisted', code: 'blocklisted' },
          { message: 'Wrong season' },
          { message: 'Custom thing', code: 'somethingNew' },
        ],
        'Sonarr'
      ),
      [
        {
          text: 'Blocklisted: this release failed or was rejected before.',
          detail: 'Release is blocklisted',
        },
        { text: 'Wrong season' },
        { text: 'Custom thing' },
      ]
    );
  });

  it('explains import reasons apart from release ones', () => {
    assert.match(
      explainRejection(intl, 'import', 'executableFile', 'Sonarr') ?? '',
      /Foreseerr won't import it/
    );
    assert.match(
      explainRejection(intl, 'import', 'multiSeason', 'Sonarr') ?? '',
      /couldn't tell which season .* Pick the episodes/
    );
    for (const kind of ['release', 'import'] as const) {
      assert.match(
        explainRejection(intl, kind, 'multipleSeries', 'Sonarr') ?? '',
        /matches more than one series in Sonarr/
      );
    }
    assert.match(
      explainRejection(intl, 'import', 'userRejectedExtension', 'Sonarr') ?? '',
      /rejected in Sonarr's settings: Foreseerr won't import it/
    );
    assert.match(
      explainRejection(intl, 'import', 'unsupportedExtension', 'Sonarr') ?? '',
      /Not a video file/
    );
    assert.equal(
      explainRejection(intl, 'import', 'blocklisted', 'Sonarr'),
      undefined,
      'a release reason'
    );
  });
});
