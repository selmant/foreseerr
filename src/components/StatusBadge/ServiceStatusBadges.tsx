import Badge from '@app/components/Common/Badge';
import StatusBadgeMini from '@app/components/Common/StatusBadgeMini';
import StatusBadge from '@app/components/StatusBadge';
import useLabelledServices, {
  useVersionName,
} from '@app/hooks/useLabelledServices';
import useRequestTargets from '@app/hooks/useRequestTargets';
import { Permission, useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import {
  mainTarget,
  slotDownloads,
  slotStatus,
} from '@app/utils/serviceRequestStatus';
import { MediaStatus } from '@shared/constants/media';
import type Media from '@shared/entity/Media';
import type { RequestTarget } from '@shared/interfaces/api/requestInterfaces';
import { useIntl } from 'react-intl';

/**
 * The labelled servers whose version concerns the viewer, as for 4K: those
 * their requests go to, and all of them for a request manager. Either the one
 * that stands for the title (`main`, for a viewer whose requests don't go to
 * the standard version) or the others. Each with what to call it: nothing for
 * the only version the viewer asks for.
 */
const useShownServices = (type: 'movie' | 'tv', main: boolean) => {
  const { hasPermission } = useUser();
  const targets = useRequestTargets(type);
  const services = useLabelledServices(type);

  return services
    .filter(({ id }) =>
      id === mainTarget(targets)
        ? main
        : !main &&
          (targets.includes(id) || hasPermission(Permission.MANAGE_REQUESTS))
    )
    .map(({ id, buttonLabel }) => ({
      id,
      label: main && targets.length === 1 ? undefined : buttonLabel,
    }));
};

/**
 * What to call the standard version in its own status badge: nothing, unless
 * another version stands for the title.
 */
export const useStandardLabel = (
  type: 'movie' | 'tv',
  media?: Media
): string | undefined => {
  const intl = useIntl();
  const targets = useRequestTargets(type);

  // The whole title is blocklisted, not one version of it.
  return mainTarget(targets) === 'standard' ||
    media?.status === MediaStatus.BLOCKLISTED
    ? undefined
    : intl.formatMessage(globalMessages.standardversion);
};

interface ServiceStatusBadgesProps {
  media?: Media;
  mediaType: 'movie' | 'tv';
  title: string;
  /** Only the version that stands for the title, instead of the others. */
  main?: boolean;
}

/**
 * One badge per labelled server that has something to show. They never get a
 * media server link: that one opens the standard copy.
 */
const ServiceStatusBadges = ({
  media,
  mediaType,
  title,
  main = false,
}: ServiceStatusBadgesProps) => {
  const services = useShownServices(mediaType, main);

  return (
    <>
      {services.map((service) => {
        const downloads = slotDownloads(media, service.id);
        return (
          <StatusBadge
            key={`service-status-${service.id}`}
            status={slotStatus(media, service.id)}
            label={service.label}
            downloadItem={downloads}
            inProgress={downloads.length > 0}
            title={title}
            tmdbId={media?.tmdbId}
            mediaType={mediaType}
          />
        );
      })}
    </>
  );
};

/** The same for one season, for use inside its disclosure button: no links. */
export const ServiceSeasonBadges = ({
  media,
  seasonNumber,
  main = false,
}: {
  media?: Media;
  seasonNumber: number;
  main?: boolean;
}) => {
  const services = useShownServices('tv', main);

  return (
    <>
      {services.map((service) => {
        const status = slotStatus(media, service.id, seasonNumber);
        const { label } = service;
        if (status === MediaStatus.UNKNOWN) {
          return null;
        }
        return (
          <div key={`service-season-status-${service.id}`}>
            <div className="hidden md:flex">
              <StatusBadge status={status} label={label} />
            </div>
            <div className="flex md:hidden">
              <StatusBadgeMini status={status} label={label} />
            </div>
          </div>
        );
      })}
    </>
  );
};

/**
 * In a request dialog: how far each version of a title or season is that the
 * request would be for.
 */
export const RequestedVersionBadges = ({
  media,
  mediaType,
  targets,
  seasonNumber,
}: {
  media?: Media;
  mediaType: 'movie' | 'tv';
  targets: RequestTarget[];
  seasonNumber?: number;
}) => {
  const intl = useIntl();
  const versionName = useVersionName(mediaType);
  const versions = targets.map((target) => {
    const status = slotStatus(media, target, seasonNumber);
    return {
      target,
      status,
      isMissing:
        status === MediaStatus.UNKNOWN || status === MediaStatus.DELETED,
    };
  });
  const notRequested = intl.formatMessage(globalMessages.notrequested);

  if (versions.every(({ isMissing }) => isMissing)) {
    return <Badge>{notRequested}</Badge>;
  }

  return (
    <div className="flex flex-wrap gap-1">
      {versions.map(({ target, status, isMissing }) => {
        const label = targets.length > 1 ? versionName(target) : undefined;
        return isMissing ? (
          <Badge key={target}>
            {label
              ? intl.formatMessage(globalMessages.labelledstatus, {
                  label,
                  status: notRequested,
                })
              : notRequested}
          </Badge>
        ) : (
          <StatusBadge key={target} status={status} label={label} />
        );
      })}
    </div>
  );
};

export default ServiceStatusBadges;
