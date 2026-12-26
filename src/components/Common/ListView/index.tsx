import PersonCard from '@app/components/PersonCard';
import TitleCard from '@app/components/TitleCard';
import {
  TitleCardBatchProvider,
  type TitleCardBatchRef,
} from '@app/components/TitleCard/TitleCardBatchContext';
import TmdbTitleCard, {
  watchlistTitleCardProps,
} from '@app/components/TitleCard/TmdbTitleCard';
import { Permission, useUser } from '@app/hooks/useUser';
import useVerticalScroll from '@app/hooks/useVerticalScroll';
import globalMessages from '@app/i18n/globalMessages';
import { MediaStatus } from '@shared/constants/media';
import type { WatchlistItem } from '@shared/interfaces/api/discoverInterfaces';
import type {
  CollectionResult,
  MovieResult,
  PersonResult,
  TvResult,
} from '@shared/models/Search';
import { useMemo } from 'react';
import { useIntl } from 'react-intl';

type ListViewProps = {
  items?: (TvResult | MovieResult | PersonResult | CollectionResult)[];
  plexItems?: WatchlistItem[];
  isEmpty?: boolean;
  isLoading?: boolean;
  isReachingEnd?: boolean;
  onScrollBottom: () => void;
  mutateParent?: () => void;
  emptyContent?: React.ReactNode;
};

const ListView = ({
  items,
  isEmpty,
  isLoading,
  onScrollBottom,
  isReachingEnd,
  plexItems,
  mutateParent,
  emptyContent,
}: ListViewProps) => {
  const intl = useIntl();
  const { hasPermission } = useUser();
  useVerticalScroll(onScrollBottom, !isLoading && !isEmpty && !isReachingEnd);

  const blocklistVisibility = hasPermission(
    [Permission.MANAGE_BLOCKLIST, Permission.VIEW_BLOCKLIST],
    { type: 'or' }
  );

  const batchRefs = useMemo((): TitleCardBatchRef[] => {
    const refs: TitleCardBatchRef[] = [];
    for (const title of items ?? []) {
      if (title.mediaType === 'movie') {
        refs.push({
          mediaType: 'movie',
          tmdbId: title.id,
          title: title.title,
          year: title.releaseDate
            ? Number(String(title.releaseDate).slice(0, 4))
            : undefined,
        });
      } else if (title.mediaType === 'tv') {
        refs.push({
          mediaType: 'tv',
          tmdbId: title.id,
          title: title.name,
          year: title.firstAirDate
            ? Number(String(title.firstAirDate).slice(0, 4))
            : undefined,
        });
      }
    }
    for (const title of plexItems ?? []) {
      if (title.mediaType === 'movie' || title.mediaType === 'tv') {
        if (title.tmdbId && title.tmdbId > 0) {
          refs.push({
            mediaType: title.mediaType,
            tmdbId: title.tmdbId,
            title: title.title,
          });
        }
      }
    }
    return refs;
  }, [items, plexItems]);

  return (
    <TitleCardBatchProvider refs={batchRefs}>
      {isEmpty &&
        (emptyContent ?? (
          <div className="mt-64 w-full text-center text-2xl text-gray-400">
            {intl.formatMessage(globalMessages.noresults)}
          </div>
        ))}
      <ul className="cards-vertical">
        {plexItems?.map((title, index) => {
          return (
            <li key={`${title.ratingKey}-${index}`}>
              <TmdbTitleCard
                {...watchlistTitleCardProps(title)}
                isAddedToWatchlist={true}
                canExpand
                mutateParent={mutateParent}
              />
            </li>
          );
        })}
        {items
          ?.filter((title) => {
            if (!blocklistVisibility)
              return (
                (title as TvResult | MovieResult).mediaInfo?.status !==
                MediaStatus.BLOCKLISTED
              );
            return title;
          })
          .map((title, index) => {
            let titleCard: React.ReactNode;

            switch (title.mediaType) {
              case 'movie':
                titleCard = (
                  <TitleCard
                    key={title.id}
                    id={title.id}
                    isAddedToWatchlist={
                      title.mediaInfo?.watchlists?.length ?? 0
                    }
                    image={title.posterPath}
                    status={title.mediaInfo?.status}
                    serviceStatuses={title.mediaInfo?.serviceStatuses}
                    summary={title.overview}
                    title={title.title}
                    userScore={title.voteAverage}
                    ratings={title.ratings}
                    year={title.releaseDate}
                    mediaType={title.mediaType}
                    inProgress={
                      (title.mediaInfo?.downloadStatus ?? []).length > 0
                    }
                    canExpand
                    mutateParent={mutateParent}
                  />
                );
                break;
              case 'tv':
                titleCard = (
                  <TitleCard
                    key={title.id}
                    id={title.id}
                    isAddedToWatchlist={
                      title.mediaInfo?.watchlists?.length ?? 0
                    }
                    image={title.posterPath}
                    status={title.mediaInfo?.status}
                    serviceStatuses={title.mediaInfo?.serviceStatuses}
                    summary={title.overview}
                    title={title.name}
                    userScore={title.voteAverage}
                    ratings={title.ratings}
                    year={title.firstAirDate}
                    mediaType={title.mediaType}
                    inProgress={
                      (title.mediaInfo?.downloadStatus ?? []).length > 0
                    }
                    canExpand
                    mutateParent={mutateParent}
                  />
                );
                break;
              case 'collection':
                titleCard = (
                  <TitleCard
                    id={title.id}
                    image={title.posterPath}
                    summary={title.overview}
                    title={title.title}
                    mediaType={title.mediaType}
                    canExpand
                  />
                );
                break;
              case 'person':
                titleCard = (
                  <PersonCard
                    personId={title.id}
                    name={title.name}
                    profilePath={title.profilePath}
                    canExpand
                  />
                );
                break;
            }

            return <li key={`${title.id}-${index}`}>{titleCard}</li>;
          })}
        {isLoading &&
          !isReachingEnd &&
          [...Array(20)].map((_item, i) => (
            <li key={`placeholder-${i}`}>
              <TitleCard.Placeholder canExpand />
            </li>
          ))}
      </ul>
    </TitleCardBatchProvider>
  );
};

export default ListView;
