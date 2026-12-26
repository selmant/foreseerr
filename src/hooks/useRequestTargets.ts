import useLabelledServices, {
  useVersionName,
} from '@app/hooks/useLabelledServices';
import { Permission, useUser } from '@app/hooks/useUser';
import { STANDARD_ONLY } from '@app/utils/serviceRequestStatus';
import type { RequestTarget } from '@shared/interfaces/api/requestInterfaces';
import type { UserSettingsGeneralResponse } from '@shared/interfaces/api/userSettingsInterfaces';
import type { MainSettings } from '@shared/lib/settings';
import { useMemo } from 'react';
import useSWR from 'swr';

const orStandard = (targets?: RequestTarget[] | null): RequestTarget[] =>
  targets?.length ? targets : STANDARD_ONLY;

/** The versions of a title that the signed-in user's requests are for. */
const useRequestTargets = (type: 'movie' | 'tv'): RequestTarget[] =>
  orStandard(useUser().user?.effectiveRequestTargets?.[type]);

/**
 * The same for the user a request is made for. Undefined while that is not
 * known: only an admin can read the default that others may follow.
 */
const useRequesterTargets = (
  type: 'movie' | 'tv',
  requesterId?: number
): RequestTarget[] | undefined => {
  const { user, hasPermission } = useUser();
  const own = useRequestTargets(type);
  // Without a labelled server everybody's requests go the same way.
  const isOther =
    !!user?.effectiveRequestTargets &&
    requesterId !== undefined &&
    requesterId !== user.id;
  const { data: requester } = useSWR<UserSettingsGeneralResponse>(
    isOther ? `/api/v1/user/${requesterId}/settings/main` : null
  );
  const { data: main } = useSWR<MainSettings>(
    isOther && hasPermission(Permission.ADMIN) ? '/api/v1/settings/main' : null
  );

  if (!isOther) {
    return own;
  }
  const targets = requester?.requestTargets?.[type];
  return targets?.length
    ? targets
    : requester && main && orStandard(main.defaultRequestTargets?.[type]);
};

/**
 * Where a new request from a dialog goes. `automaticVersions` is set when the
 * server routes it, which takes a request that names no server; it lists the
 * versions, and is empty when they are not known.
 */
export const useRequestRouting = (
  type: 'movie' | 'tv',
  {
    is4k,
    requesterId,
    serverId,
  }: {
    is4k: boolean;
    requesterId?: number;
    /** The server chosen in the dialog, which outranks the routing. */
    serverId?: number;
  }
): { targets: RequestTarget[]; automaticVersions?: string } => {
  const requesterTargets = useRequesterTargets(type, requesterId);
  const routed =
    !is4k && !requesterTargets?.every((target) => target === 'standard');
  const services = useLabelledServices(routed ? type : undefined);
  const versionName = useVersionName(routed ? type : undefined);

  return useMemo(() => {
    if (!routed) {
      return { targets: STANDARD_ONLY };
    }
    return {
      targets:
        serverId !== undefined
          ? STANDARD_ONLY
          : (requesterTargets ?? [
              'standard',
              ...services.map((service) => service.id),
            ]),
      automaticVersions: (requesterTargets ?? [])
        .map(versionName)
        .filter(Boolean)
        .join(', '),
    };
  }, [requesterTargets, routed, serverId, services, versionName]);
};

export default useRequestTargets;
