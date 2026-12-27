import Season from '@app/components/TvDetails/Season';
import { MediaRequestStatus } from '@shared/constants/media';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import { SWRConfig } from 'swr';

const render = (season: { episodeRequestsEnabled?: boolean }) =>
  renderToStaticMarkup(
    <SWRConfig
      value={{
        provider: () => new Map(),
        fallback: {
          '/api/v1/auth/me': { id: 1, permissions: 2 },
          '/api/v1/tv/1396/season/1': {
            ...season,
            episodes: [
              { id: 11, episodeNumber: 1, name: 'One' },
              { id: 12, episodeNumber: 2, name: 'Two' },
            ],
          },
        },
      }}
    >
      <IntlProvider locale="en">
        <MemoryRouter>
          <Season
            tvId={1396}
            seasonNumber={1}
            episodeRequestsEnabled
            episodeRequestStates={[
              {
                tvdbId: 11,
                episodeStatus: MediaRequestStatus.PENDING,
                requestStatus: MediaRequestStatus.PENDING,
                requestId: 1,
              },
            ]}
          />
        </MemoryRouter>
      </IntlProvider>
    </SWRConfig>
  );

describe('Season episode requests', () => {
  it('offers them and shows their status by the TVDB ids', () => {
    const markup = render({});
    assert.ok(markup.includes('episode-request-status-11'));
    assert.ok(markup.includes('episode-quick-request-12'));
  });

  it("leaves both out when the episodes are TMDB's", () => {
    const markup = render({ episodeRequestsEnabled: false });
    assert.ok(markup.includes('2 - Two'));
    assert.equal(markup.includes('episode-request-status-'), false);
    assert.equal(markup.includes('episode-quick-request-12'), false);
  });
});
