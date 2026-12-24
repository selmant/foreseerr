import LibraryPlayCard from '@app/components/Library/LibraryPlayCard';
import LibraryTitlePanels from '@app/components/Library/LibraryTitlePanels';
import {
  browseStateFromQuery,
  libraryBrowseApiPath,
  libraryBrowsePath,
} from '@app/components/Library/browseUrlState';
import { libraryMediaActionRefs } from '@app/components/Library/libraryPosterWatchMark';
import Slider from '@app/components/Slider';
import { TitleCardBatchProvider } from '@app/components/TitleCard/TitleCardBatchContext';
import defineMessages from '@app/utils/defineMessages';
import type {
  LibraryBrowseResponse,
  LibraryTitle,
} from '@shared/interfaces/api/libraryInterfaces';
import { useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import useSWR from 'swr';

const messages = defineMessages('components.Library.LibrarySearchResults', {
  inLibrary: 'In Your Library',
  inLibraryCount:
    '{count, plural, one {# matching title} other {# matching titles}}',
  seeAll: 'See all in Library',
});

export const useLibrarySearch = (term: string) => {
  const state = browseStateFromQuery({ q: term, sort: 'title', order: 'asc' });
  const { data, mutate, isLoading } = useSWR<LibraryBrowseResponse>(
    term ? libraryBrowseApiPath(state) : null
  );
  const items = data && !data.code ? data.results : [];
  return {
    items,
    total: data?.pageInfo.results ?? items.length,
    browseHref: libraryBrowsePath(state),
    mutate,
    isLoading,
  };
};

const LibrarySearchResults = ({
  items,
  total,
  browseHref,
  mutate,
}: ReturnType<typeof useLibrarySearch>) => {
  const intl = useIntl();
  const [inspectorItem, setInspectorItem] = useState<LibraryTitle | null>(null);

  if (!items.length) return null;

  return (
    <>
      <section aria-labelledby="search-library-results" className="mb-6">
        <div className="slider-header">
          <div className="min-w-0">
            <h2
              id="search-library-results"
              className="text-xl font-bold text-gray-200 sm:text-2xl"
            >
              {intl.formatMessage(messages.inLibrary)}
            </h2>
            <p className="mt-1 text-sm leading-6 text-gray-400">
              {intl.formatMessage(messages.inLibraryCount, { count: total })}
              {' · '}
              <Link
                to={browseHref}
                className="text-gray-300 underline underline-offset-4 transition hover:text-white focus-visible:outline focus-visible:outline-2 focus-visible:outline-indigo-500"
              >
                {intl.formatMessage(messages.seeAll)}
              </Link>
            </p>
          </div>
        </div>
        <TitleCardBatchProvider refs={libraryMediaActionRefs(items)}>
          <Slider
            sliderKey="search-library"
            ariaLabel={intl.formatMessage(messages.inLibrary)}
            isLoading={false}
            seeMore={{
              url: browseHref,
              posters: items.slice(0, 4).map((item) => item.posterUrl),
              imageType: 'library',
              label: intl.formatMessage(messages.seeAll),
            }}
            items={items.map((item) => (
              <LibraryPlayCard
                key={item.jellyfinItemId}
                item={item}
                surface="overview"
                onOpen={setInspectorItem}
              />
            ))}
          />
        </TitleCardBatchProvider>
      </section>
      <LibraryTitlePanels
        item={inspectorItem}
        onClose={() => setInspectorItem(null)}
        revalidate={mutate}
      />
    </>
  );
};

export default LibrarySearchResults;
