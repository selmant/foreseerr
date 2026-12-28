import globalMessages from '@app/i18n/globalMessages';
import {
  isLabelledServer,
  requestTarget,
  type LabelledServer,
} from '@app/utils/serviceRequestStatus';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { RequestTarget } from '@shared/interfaces/api/requestInterfaces';
import type { ServiceCommonServer } from '@shared/interfaces/api/serviceInterfaces';
import { uniqBy } from 'lodash';
import { useCallback, useMemo } from 'react';
import { useIntl } from 'react-intl';
import useSWR from 'swr';

/** As below, but undefined until the servers are loaded. */
const useLoadedServices = (
  type?: 'movie' | 'tv'
): LabelledServer[] | undefined => {
  const { data } = useSWR<ServiceCommonServer[]>(
    type ? `/api/v1/service/${type === 'movie' ? 'radarr' : 'sonarr'}` : null
  );

  return useMemo(() => data?.filter(isLabelledServer), [data]);
};

const NO_SERVICES: LabelledServer[] = [];

/** The Radarr or Sonarr servers that keep a version of their own. */
const useLabelledServices = (type?: 'movie' | 'tv'): LabelledServer[] =>
  useLoadedServices(type) ?? NO_SERVICES;

/** Whether requests of either type can go to a labelled server at all. */
export const useHasLabelledServices = (): boolean => {
  const movie = useLabelledServices('movie');
  const tv = useLabelledServices('tv');
  return movie.length > 0 || tv.length > 0;
};

/** How a version name reads: case and extra spaces make no other name. */
const readsAs = (name: string) =>
  name.trim().split(/\s+/).join(' ').toLowerCase();

/** The version names of the labelled servers of both types, each once. */
export const useVersionNames = (): string[] => {
  const movie = useLabelledServices('movie');
  const tv = useLabelledServices('tv');
  return useMemo(() => {
    const names = [...movie, ...tv].map((server) => server.buttonLabel.trim());
    return uniqBy(names, readsAs);
  }, [movie, tv]);
};

/**
 * Names versions of a title. Requests outlive their server, so one that is
 * gone gets a neutral name with its id, as in notifications; while the servers
 * load there is none. Without a `type` nothing is loaded.
 */
export const useVersionName = (type?: 'movie' | 'tv') => {
  const intl = useIntl();
  const services = useLoadedServices(type);

  return useCallback(
    (target: RequestTarget): string | undefined =>
      target === 'standard'
        ? intl.formatMessage(globalMessages.standardversion)
        : services &&
          (services.find((server) => server.id === target)?.buttonLabel ??
            intl.formatMessage(globalMessages.removedserver, { id: target })),
    [intl, services]
  );
};

/** The name of the labelled server a request is for, if it is for one. */
export const useRequestServiceLabel = (
  request?: Pick<MediaRequest, 'type' | 'isServiceRequest' | 'serverId'>
): string | undefined => {
  const versionName = useVersionName(
    request?.isServiceRequest ? request.type : undefined
  );
  return request?.isServiceRequest
    ? versionName(requestTarget(request))
    : undefined;
};

export default useLabelledServices;
