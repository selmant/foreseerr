import Button from '@app/components/Common/Button';
import EmptyState from '@app/components/Common/EmptyState';
import Header from '@app/components/Common/Header';
import LinkButton from '@app/components/Common/LinkButton';
import LoadingSpinner from '@app/components/Common/LoadingSpinner';
import PageTitle from '@app/components/Common/PageTitle';
import LibraryBrowseFilters from '@app/components/Library/LibraryBrowseFilters';
import LibraryBrowseGrid from '@app/components/Library/LibraryBrowseGrid';
import LibraryBrowseToolbar from '@app/components/Library/LibraryBrowseToolbar';
import LibraryTitlePanels from '@app/components/Library/LibraryTitlePanels';
import {
  LIBRARY_PAGE_SIZE,
  browseStateFromParams,
  libraryBrowseApiPath,
  libraryBrowsePath,
  restoreBrowseScroll,
  serializeBrowseApiQuery,
  storeBrowseScroll,
  storeDensity,
  type LibraryBrowsePageState,
} from '@app/components/Library/browseUrlState';
import useLibraryInfiniteScroll from '@app/components/Library/useLibraryInfiniteScroll';
import useMediaServerName from '@app/hooks/useMediaServerName';
import defineMessages from '@app/utils/defineMessages';
import { buildPath } from '@app/utils/routing';
import {
  ExclamationTriangleIcon,
  LinkIcon,
  ServerIcon,
} from '@heroicons/react/24/outline';
import type {
  LibraryBrowseResponse,
  LibraryFacetsResponse,
  LibraryTitle,
} from '@shared/interfaces/api/libraryInterfaces';
import { countActiveLibraryBrowseFilters } from '@shared/lib/libraryBrowseQuery';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { useLocation, useNavigate, useSearchParams } from 'react-router';
import useSWR from 'swr';
import useSWRInfinite from 'swr/infinite';

const messages = defineMessages('components.Library.LibraryBrowse', {
  library: 'Library',
  browse: 'Browse',
  searchDiscover: 'Search Discover for “{query}”',
  subtitle: 'Search and filter everything in your {mediaServerName} library.',
  notLinkedTitle: '{mediaServerName} account not linked',
  notLinked:
    'Link your {mediaServerName} account in settings to browse your library.',
  linkAccount: 'Link Account',
  unsupportedTitle: 'Library needs Jellyfin or Silo',
  unsupported:
    'Complete Library browse requires a Jellyfin or Silo media server.',
  unreachable: 'Could not reach {mediaServerName}.',
  unreachableDescription:
    'Check that your {mediaServerName} server is running, then try again.',
  retry: 'Retry',
});

const LibraryBrowse = () => {
  const intl = useIntl();
  const serverName = useMediaServerName();
  const navigate = useNavigate();
  const location = useLocation();
  const [params] = useSearchParams();
  const sentinelRef = useRef<HTMLDivElement>(null);
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [inspectorItem, setInspectorItem] = useState<LibraryTitle | null>(null);

  const state = useMemo(() => browseStateFromParams(params), [params]);

  const applyPatch = (patch: Partial<LibraryBrowsePageState>) => {
    void navigate(libraryBrowsePath({ ...state, ...patch }), {
      replace: true,
      // Filters and density must not discard text still being typed.
      state: { keepSearchDraft: patch.q === undefined },
    });
  };

  const resetFilters = () =>
    applyPatch({
      watched: undefined,
      genre: undefined,
      yearFrom: undefined,
      yearTo: undefined,
    });

  const resetBrowse = () => {
    applyPatch({
      q: '',
      mediaType: undefined,
      watched: undefined,
      genre: undefined,
      yearFrom: undefined,
      yearTo: undefined,
    });
  };

  const {
    data: facets,
    error: facetsError,
    isValidating: facetsLoading,
    mutate: retryFacets,
  } = useSWR<LibraryFacetsResponse>(
    `/api/v1/library/facets${
      state.mediaType ? `?mediaType=${state.mediaType}` : ''
    }`
  );

  const scopeKey = serializeBrowseApiQuery({ ...state, skip: 0 }).toString();
  const {
    data: pages,
    error,
    isValidating,
    mutate,
    setSize,
    size,
  } = useSWRInfinite<LibraryBrowseResponse>(
    (pageIndex, previousPageData) => {
      if (
        previousPageData &&
        previousPageData.pageInfo.page >= previousPageData.pageInfo.pages
      ) {
        return null;
      }
      return libraryBrowseApiPath({
        ...state,
        take: LIBRARY_PAGE_SIZE,
        skip: pageIndex * LIBRARY_PAGE_SIZE,
      });
    },
    { revalidateFirstPage: false }
  );

  useEffect(() => {
    setSize(1);
  }, [scopeKey, setSize]);

  const items = pages?.flatMap((page) => page.results) ?? [];
  const code = pages?.[0]?.code ?? facets?.code;
  const pageError = Boolean(
    error || pages?.some((page) => page.code === 'server_unreachable')
  );
  const total = pages?.[0]?.pageInfo.results;
  const lastPage = pages?.[pages.length - 1];
  const reachedEnd =
    !lastPage || lastPage.pageInfo.page >= lastPage.pageInfo.pages;
  const loadingInitial = !pages && !error;
  const loadingMore =
    isValidating && !!pages && typeof pages[size - 1] === 'undefined';

  const loadMore = useCallback(() => {
    if (!isValidating && !reachedEnd && !pageError) {
      void setSize((current) => current + 1).catch(() => undefined);
    }
  }, [pageError, isValidating, reachedEnd, setSize]);

  useLibraryInfiniteScroll(
    sentinelRef,
    loadMore,
    !loadingInitial && !loadingMore && !reachedEnd && !pageError
  );

  useEffect(() => {
    const scrollY = restoreBrowseScroll();
    if (scrollY != null) {
      window.scrollTo(0, scrollY);
    }
  }, []);

  const openDetails = (item: LibraryTitle) => {
    storeBrowseScroll(window.scrollY);
    setInspectorItem(item);
  };

  const discoverLink = state.q && (
    <LinkButton
      to={buildPath('/search', { query: state.q })}
      state={{ searchFrom: location.pathname + location.search }}
      className="min-h-11 max-w-full whitespace-normal text-center [overflow-wrap:anywhere]"
      buttonType={items.length ? 'default' : 'primary'}
      onClick={() => window.scrollTo(0, 0)}
    >
      {intl.formatMessage(messages.searchDiscover, { query: state.q })}
    </LinkButton>
  );

  const status =
    code === 'not_linked'
      ? {
          icon: LinkIcon,
          title: intl.formatMessage(messages.notLinkedTitle, {
            mediaServerName: serverName,
          }),
          description: intl.formatMessage(messages.notLinked, {
            mediaServerName: serverName,
          }),
          action: (
            <LinkButton
              className="min-h-11"
              to="/profile/settings/linked-accounts"
              buttonType="primary"
            >
              <LinkIcon />
              <span>{intl.formatMessage(messages.linkAccount)}</span>
            </LinkButton>
          ),
        }
      : code === 'unsupported_media_server'
        ? {
            icon: ServerIcon,
            title: intl.formatMessage(messages.unsupportedTitle),
            description: intl.formatMessage(messages.unsupported),
          }
        : code === 'server_unreachable' && !items.length
          ? {
              icon: ExclamationTriangleIcon,
              title: intl.formatMessage(messages.unreachable, {
                mediaServerName: serverName,
              }),
              description: intl.formatMessage(messages.unreachableDescription, {
                mediaServerName: serverName,
              }),
              action: (
                <Button
                  className="min-h-11"
                  aria-disabled={isValidating}
                  onClick={() => {
                    if (!isValidating) void mutate().catch(() => undefined);
                  }}
                >
                  {intl.formatMessage(messages.retry)}
                </Button>
              ),
            }
          : null;

  return (
    <>
      <PageTitle
        title={[
          intl.formatMessage(messages.browse),
          intl.formatMessage(messages.library),
        ]}
      />
      <div className="mb-4">
        <Header
          subtext={intl.formatMessage(messages.subtitle, {
            mediaServerName: serverName,
          })}
        >
          {intl.formatMessage(messages.library)}
        </Header>
      </div>
      {status ? (
        <div className="mt-6">
          <EmptyState
            icon={status.icon}
            title={status.title}
            description={status.description}
            action={status.action}
          />
        </div>
      ) : (
        <>
          <LibraryBrowseToolbar
            state={state}
            density={state.density}
            resultCount={total}
            onChange={applyPatch}
            onDensityChange={(density) => {
              storeDensity(density);
              applyPatch({ density });
            }}
            onOpenFilters={() => setFiltersOpen(true)}
            onResetFilters={resetFilters}
          />
          <LibraryBrowseFilters
            show={filtersOpen}
            onClose={() => setFiltersOpen(false)}
            state={state}
            genres={facets?.genres ?? []}
            yearMin={facets?.yearMin}
            yearMax={facets?.yearMax}
            resultCount={total}
            loadingResults={loadingInitial || isValidating}
            genresLoading={facetsLoading}
            genresError={Boolean(
              facetsError || facets?.code === 'server_unreachable'
            )}
            onRetryGenres={() => void retryFacets().catch(() => undefined)}
            onChange={applyPatch}
            onReset={resetFilters}
          />
          {loadingInitial ? (
            <LoadingSpinner />
          ) : (
            <LibraryBrowseGrid
              items={items}
              density={state.density}
              loading={loadingMore}
              busy={isValidating}
              totalCount={total}
              error={pageError}
              reachedEnd={reachedEnd}
              onRetry={() => {
                void mutate().catch(() => undefined);
              }}
              onLoadMore={loadMore}
              onOpen={openDetails}
              hasFilters={Boolean(
                state.q ||
                state.mediaType ||
                countActiveLibraryBrowseFilters(state)
              )}
              discoverLink={discoverLink}
              onReset={resetBrowse}
              sentinelRef={sentinelRef}
            />
          )}
        </>
      )}
      {discoverLink && (status || pageError || items.length > 0) && (
        <div className="mt-6 flex justify-center">{discoverLink}</div>
      )}
      <LibraryTitlePanels
        item={inspectorItem}
        onClose={() => setInspectorItem(null)}
        revalidate={mutate}
      />
    </>
  );
};

export default LibraryBrowse;
