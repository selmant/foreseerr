import { useMemo } from 'react';
import { useIntl } from 'react-intl';

/** Names a language by its code (`tur`, `tr`, `pt-BR`) in the user's own. */
const useLanguageName = (): ((code: string) => string) => {
  const { locale } = useIntl();
  return useMemo(() => {
    let names: Intl.DisplayNames | undefined;
    try {
      names = new Intl.DisplayNames([locale], { type: 'language' });
    } catch {
      names = undefined;
    }
    return (code) => {
      try {
        return names?.of(code) ?? code.toUpperCase();
      } catch {
        return code.toUpperCase();
      }
    };
  }, [locale]);
};

export default useLanguageName;
