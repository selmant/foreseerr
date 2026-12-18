import LibraryInspector from '@app/components/Library/LibraryInspector';
import ManageSlideOver from '@app/components/ManageSlideOver';
import { registerLibraryShelfRevalidator } from '@app/utils/mediaActionInvalidation';
import type { LibraryTitle } from '@shared/interfaces/api/libraryInterfaces';
import type { MovieDetails } from '@shared/models/Movie';
import type { TvDetails } from '@shared/models/Tv';
import { useCallback, useEffect, useState } from 'react';
import { useSWRConfig } from 'swr';

interface LibraryTitlePanelsProps {
  item: LibraryTitle | null;
  onClose: () => void;
  revalidate: () => Promise<unknown>;
}

const LibraryTitlePanels = ({
  item,
  onClose,
  revalidate,
}: LibraryTitlePanelsProps) => {
  const { mutate } = useSWRConfig();
  const [managedTitle, setManagedTitle] = useState<
    | { data: MovieDetails; mediaType: 'movie' }
    | { data: TvDetails; mediaType: 'tv' }
    | null
  >(null);
  const [showManager, setShowManager] = useState(false);

  const refresh = useCallback(async () => {
    await Promise.all([
      revalidate(),
      managedTitle &&
        mutate(`/api/v1/${managedTitle.mediaType}/${managedTitle.data.id}`),
    ]);
  }, [managedTitle, mutate, revalidate]);

  useEffect(() => registerLibraryShelfRevalidator(refresh), [refresh]);

  const openManager = (data: MovieDetails | TvDetails) => {
    onClose();
    setManagedTitle(
      'title' in data ? { data, mediaType: 'movie' } : { data, mediaType: 'tv' }
    );
    setShowManager(true);
  };

  return (
    <>
      <LibraryInspector item={item} onClose={onClose} onManage={openManager} />
      {managedTitle && (
        <ManageSlideOver
          {...managedTitle}
          show={showManager}
          revalidate={() => void refresh().catch(() => undefined)}
          onClose={() => setShowManager(false)}
        />
      )}
    </>
  );
};

export default LibraryTitlePanels;
