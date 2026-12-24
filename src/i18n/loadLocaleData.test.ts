import globalMessages from '@app/i18n/globalMessages';
import assert from 'node:assert/strict';
import { it } from 'node:test';
import { createIntl } from 'react-intl';
import { loadLocaleData } from './loadLocaleData';

it('loads Ukrainian messages directly for React Intl', async () => {
  const messages = await loadLocaleData('uk');
  // Bun also exposes JSON keys as named exports, which can mask a wrapped module.
  assert.equal(Object.hasOwn(messages, 'default'), false);
  const intl = createIntl({ locale: 'uk', messages });
  assert.equal(intl.formatMessage(globalMessages.settings), 'Налаштування');
});
