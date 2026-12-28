import { handleLibraryPlayClick } from '@app/components/Library/libraryPlayAction';
import { usePlayInApp } from '@app/context/foreseerrPlayer';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { Menu, MenuButton, MenuItem, MenuItems } from '@headlessui/react';
import { ChevronDownIcon, PlayIcon } from '@heroicons/react/24/solid';
import type { LibraryVersion } from '@shared/interfaces/api/libraryInterfaces';
import type { ReactNode } from 'react';
import { useIntl } from 'react-intl';

const messages = defineMessages('components.Library.PlayVersions', {
  chooseVersion: 'Choose a version of {title}',
});

interface PlayVersionsProps {
  versions?: LibraryVersion[];
  title: string;
  className?: string;
  /** The play button. It starts the first of the versions. */
  children: ReactNode;
}

/**
 * Puts a menu with every version of a title beside its play button. A title
 * with one version keeps its button as it is.
 */
const PlayVersions = ({
  versions,
  title,
  className = '',
  children,
}: PlayVersionsProps) => {
  const intl = useIntl();
  const play = usePlayInApp();

  if (!versions || versions.length < 2) {
    return children;
  }

  const label = intl.formatMessage(messages.chooseVersion, { title });

  return (
    <Menu
      as="div"
      className={`inline-flex min-w-0 max-w-full [&>a]:min-w-0 [&>a]:flex-1 [&>a]:rounded-r-none ${className}`}
    >
      {children}
      <MenuButton
        type="button"
        aria-label={label}
        className="inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded-r-md border border-l-0 border-indigo-500 bg-indigo-600/80 text-white transition hover:bg-indigo-600 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-indigo-200"
        onClick={(event) => event.stopPropagation()}
      >
        <ChevronDownIcon className="h-4 w-4" aria-hidden />
      </MenuButton>
      {/* It opens outside the panel or card that holds the button. The data
          attribute lets the focus trap of a slide-over hand it the focus. */}
      <MenuItems
        anchor="bottom start"
        modal={false}
        aria-label={label}
        data-react-aria-top-layer
        className="z-[100] w-60 max-w-[calc(100vw-1rem)] overflow-y-auto overscroll-contain rounded-lg border border-indigo-500 bg-gray-800 p-1 text-white shadow-xl outline-none [--anchor-gap:8px] [--anchor-padding:8px]"
      >
        {versions.map((version) => {
          const name =
            version.name ?? intl.formatMessage(globalMessages.standardversion);
          return (
            <MenuItem key={version.jellyfinItemId}>
              {({ close }) => (
                <a
                  href={version.mediaUrl}
                  className="flex min-h-11 w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm data-[focus]:bg-indigo-600"
                  onClick={(event) => {
                    event.stopPropagation();
                    if (
                      handleLibraryPlayClick(event, play, {
                        provider: 'jellyfin',
                        itemId: version.jellyfinItemId,
                        fallbackUrl: version.mediaUrl ?? '',
                        label: `${title} · ${name}`,
                        quality: 'standard',
                      })
                    )
                      close();
                  }}
                >
                  <PlayIcon className="h-4 w-4 shrink-0" aria-hidden />
                  <span className="min-w-0 break-words">{name}</span>
                </a>
              )}
            </MenuItem>
          );
        })}
      </MenuItems>
    </Menu>
  );
};

export default PlayVersions;
