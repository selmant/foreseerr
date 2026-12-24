import type { AvailableLocale } from '@shared/types/languages';

type Messages = Record<string, string>;

const importLocale = (
  locale: AvailableLocale
): Promise<{ default: Messages }> => {
  switch (locale) {
    case 'ar':
      return import('./locale/ar.json');
    case 'bg':
      return import('./locale/bg.json');
    case 'ca':
      return import('./locale/ca.json');
    case 'cs':
      return import('./locale/cs.json');
    case 'da':
      return import('./locale/da.json');
    case 'de':
      return import('./locale/de.json');
    case 'el':
      return import('./locale/el.json');
    case 'es':
      return import('./locale/es.json');
    case 'es-MX':
      return import('./locale/es_MX.json');
    case 'et':
      return import('./locale/et.json');
    case 'fi':
      return import('./locale/fi.json');
    case 'fr':
      return import('./locale/fr.json');
    case 'he':
      return import('./locale/he.json');
    case 'hi':
      return import('./locale/hi.json');
    case 'hr':
      return import('./locale/hr.json');
    case 'hu':
      return import('./locale/hu.json');
    case 'it':
      return import('./locale/it.json');
    case 'ja':
      return import('./locale/ja.json');
    case 'ko':
      return import('./locale/ko.json');
    case 'lb':
      return import('./locale/lb.json');
    case 'lt':
      return import('./locale/lt.json');
    case 'nb-NO':
      return import('./locale/nb_NO.json');
    case 'nl':
      return import('./locale/nl.json');
    case 'pl':
      return import('./locale/pl.json');
    case 'pt-BR':
      return import('./locale/pt_BR.json');
    case 'pt-PT':
      return import('./locale/pt_PT.json');
    case 'ro':
      return import('./locale/ro.json');
    case 'ru':
      return import('./locale/ru.json');
    case 'sq':
      return import('./locale/sq.json');
    case 'sr':
      return import('./locale/sr.json');
    case 'sv':
      return import('./locale/sv.json');
    case 'tr':
      return import('./locale/tr.json');
    case 'uk':
      return import('./locale/uk.json');
    case 'vi':
      return import('./locale/vi.json');
    case 'zh-CN':
      return import('./locale/zh_Hans.json');
    case 'zh-TW':
      return import('./locale/zh_Hant.json');
    default:
      return import('./locale/en.json');
  }
};

export const loadLocaleData = async (
  locale: AvailableLocale
): Promise<Messages> => (await importLocale(locale)).default;
