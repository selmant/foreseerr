import LibraryPosterCard from '@app/components/Library/LibraryPosterCard';
import Slider from '@app/components/Slider';
import TmdbTitleCard from '@app/components/TitleCard/TmdbTitleCard';
import useSettings from '@app/hooks/useSettings';
import { Permission, useUser } from '@app/hooks/useUser';
import defineMessages from '@app/utils/defineMessages';
import { MediaServerType } from '@shared/constants/server';
import type { LibraryBrowseResponse } from '@shared/interfaces/api/libraryInterfaces';
import type { MediaResultsResponse } from '@shared/interfaces/api/mediaInterfaces';
import { useIntl } from 'react-intl';
import { useNavigate } from 'react-router';
import useSWR from 'swr';

const messages = defineMessages('components.Discover.RecentlyAddedSlider', {
  recentlyAdded: 'Recently Added',
});

const RecentlyAddedSlider = () => {
  const intl = useIntl();
  const navigate = useNavigate();
  const { hasPermission } = useUser();
  const { currentSettings } = useSettings();
  const allowed = hasPermission(
    [Permission.MANAGE_REQUESTS, Permission.RECENT_VIEW],
    { type: 'or' }
  );
  // The scan timestamp can differ from Jellyfin's actual date added.
  // Use the same user-scoped ordering as Library for linked accounts.
  const jellyfin = currentSettings.mediaServerType === MediaServerType.JELLYFIN;
  const { data: library, error: libraryError } = useSWR<LibraryBrowseResponse>(
    allowed && jellyfin
      ? '/api/v1/library/browse?sort=dateAdded&order=desc&take=20'
      : null,
    { revalidateOnMount: true }
  );
  const fallback =
    !jellyfin ||
    library?.code === 'not_linked' ||
    library?.code === 'unsupported_media_server';
  const { data: media, error: mediaError } = useSWR<MediaResultsResponse>(
    allowed && fallback
      ? '/api/v1/media?filter=allavailable&take=20&sort=mediaAdded'
      : null,
    { revalidateOnMount: true }
  );

  const data = fallback ? media : library;
  if (
    !allowed ||
    (data && !data.results.length) ||
    (!data && (fallback ? mediaError : libraryError))
  ) {
    return null;
  }

  const items = fallback
    ? media?.results.map((item) => (
        <TmdbTitleCard
          key={item.id}
          id={item.id}
          tmdbId={item.tmdbId}
          tvdbId={item.tvdbId}
          type={item.mediaType}
        />
      ))
    : library?.results.map((item) =>
        item.tmdbId && item.mediaId ? (
          <TmdbTitleCard
            key={item.jellyfinItemId}
            id={item.mediaId}
            tmdbId={item.tmdbId}
            type={item.mediaType}
            title={item.title}
          />
        ) : (
          <LibraryPosterCard
            key={item.jellyfinItemId}
            item={item}
            onOpen={() =>
              navigate(`/library/browse?q=${encodeURIComponent(item.title)}`)
            }
          />
        )
      );

  return (
    <>
      <div className="slider-header">
        <div className="slider-title">
          <span>{intl.formatMessage(messages.recentlyAdded)}</span>
        </div>
      </div>
      <Slider sliderKey="media" isLoading={!data} items={items ?? []} />
    </>
  );
};

export default RecentlyAddedSlider;
