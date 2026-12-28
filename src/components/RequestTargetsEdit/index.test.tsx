import RequestTargetsEdit from '@app/components/RequestTargetsEdit';
import type { RequestTarget } from '@shared/interfaces/api/requestInterfaces';
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { IntlProvider } from 'react-intl';
import { SWRConfig } from 'swr';

const render = (value?: RequestTarget[], buttonLabel?: string) =>
  renderToStaticMarkup(
    <SWRConfig
      value={{
        provider: () => new Map(),
        fallback: {
          '/api/v1/service/radarr': [
            { id: 0, name: 'Main' },
            { id: 7, name: 'Dub', buttonLabel },
          ],
        },
      }}
    >
      <IntlProvider locale="en" onError={() => undefined}>
        <RequestTargetsEdit
          type="movie"
          tip="Tip"
          value={value}
          onChange={() => undefined}
        />
      </IntlProvider>
    </SWRConfig>
  );

const checked = (markup: string) =>
  [...markup.matchAll(/<input[^>]*id="[^"]*-(\w+)"[^>]*>/g)]
    .filter(([input]) => input.includes('checked'))
    .map(([, target]) => target);

describe('RequestTargetsEdit', () => {
  it('is only there with a labelled server of the type', () => {
    assert.equal(render(['standard']), '');
    assert.ok(render(['standard'], 'Dub').includes('Send Movie Requests To'));
  });

  it('has a box for each version', () => {
    const markup = render([7], 'Türkçe Dublaj');
    assert.ok(markup.includes('Standard'));
    assert.ok(markup.includes('Türkçe Dublaj'));
    assert.deepEqual(checked(markup), ['7']);
    assert.deepEqual(checked(render(['standard', 7], 'Dub')), [
      'standard',
      '7',
    ]);
  });

  it('asks for at least one version', () => {
    const required = 'Select at least one version';
    assert.ok(render([], 'Dub').includes(required));
    assert.equal(render([7], 'Dub').includes(required), false);
    // Unknown is not the same as none.
    assert.equal(render(undefined, 'Dub').includes(required), false);
  });
});
