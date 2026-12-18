import {
  browseStateFromParams,
  LIBRARY_BROWSE,
  libraryBrowsePath,
} from '@app/components/Library/browseUrlState';
import { buildPath } from '@app/utils/routing';
import { useCallback, useEffect, useState } from 'react';
import {
  useLocation,
  useNavigate,
  useNavigation,
  useNavigationType,
} from 'react-router';

const searchScopeFor = (pathname: string) =>
  pathname === '/library' || pathname.startsWith('/library/')
    ? 'library'
    : 'discover';

const useSearchInput = () => {
  const navigate = useNavigate();
  const location = useLocation();
  const action = useNavigationType();
  const { location: pending } = useNavigation();
  const pathname = location.pathname.replace(/\/$/, '') || '/';
  const scope = searchScopeFor(pathname);
  const onBrowse = pathname === LIBRARY_BROWSE;
  const onSearch = pathname === '/search';
  const params = new URLSearchParams(location.search);
  const query =
    (onBrowse ? params.get('q') : onSearch ? params.get('query') : '') ?? '';
  const currentPath = location.pathname + location.search + location.hash;
  const [draft, setDraft] = useState<string | null>(null);
  const searchValue = draft ?? query;

  // Only edits can start a search. Back, Forward, reset and unrelated links
  // restore the URL without scheduling another navigation.
  useEffect(() => {
    if (action === 'POP' || !location.state?.keepSearchDraft) {
      setDraft(null);
    }
  }, [action, location]);

  const commit = useCallback(
    (term: string) => {
      if (term === query || (!term && !onBrowse)) return;
      const to =
        scope === 'library'
          ? libraryBrowsePath({
              ...browseStateFromParams(
                new URLSearchParams(onBrowse ? location.search : '')
              ),
              q: term || undefined,
            })
          : buildPath('/search', { query: term });
      const replace = onBrowse || onSearch;
      void navigate(to, {
        replace,
        state: {
          keepSearchDraft: true,
          searchFrom: onSearch ? location.state?.searchFrom : currentPath,
        },
      });
      if (!replace) window.scrollTo(0, 0);
    },
    [
      currentPath,
      location.search,
      location.state,
      navigate,
      onBrowse,
      onSearch,
      query,
      scope,
    ]
  );

  useEffect(() => {
    if (pending || draft === null || draft.trim() === query) return;
    const timer = setTimeout(() => commit(draft.trim()), 300);
    return () => clearTimeout(timer);
  }, [commit, draft, pending, query]);

  const clear = () => {
    setDraft('');
    if (onBrowse && query) {
      commit('');
    } else if (onSearch) {
      void navigate(location.state?.searchFrom ?? '/', { replace: true });
      window.scrollTo(0, 0);
    } else if (pending?.state?.keepSearchDraft) {
      // Supersede a search whose lazy route hasn't mounted yet.
      void navigate(currentPath, { replace: true, state: location.state });
    }
  };

  const submit = () => {
    const term = searchValue.trim();
    if (!term) {
      clear();
      return false;
    }
    setDraft(term);
    commit(term);
    return true;
  };

  const setSearchValue = (value: string) => {
    if (!value && (scope === 'library' || pending?.state?.keepSearchDraft)) {
      clear();
    } else {
      setDraft(value);
    }
  };

  return { scope, searchValue, setSearchValue, clear, submit };
};

export default useSearchInput;
