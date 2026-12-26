import { UserType } from '@shared/constants/user';
import type { RequestTargets } from '@shared/interfaces/api/requestInterfaces';
import type { PermissionCheckOptions } from '@shared/lib/permissions';
import { hasPermission, Permission } from '@shared/lib/permissions';
import type { NotificationAgentKey } from '@shared/lib/settings';
import { useLocation } from 'react-router';
import type { MutatorCallback } from 'swr';
import useSWR from 'swr';

export { Permission, UserType };
export type { PermissionCheckOptions };

export interface User {
  id: number;
  warnings: string[];
  plexUsername?: string | null;
  jellyfinUsername?: string | null;
  username?: string;
  displayName: string;
  email: string;
  avatar: string;
  permissions: number;
  userType: number;
  createdAt: Date;
  updatedAt: Date;
  requestCount: number;
  settings?: UserSettings;
  /** Only on the signed-in user, and only when a labelled server exists. */
  effectiveRequestTargets?: RequestTargets;
}

type NotificationAgentTypes = Record<NotificationAgentKey, number>;

export interface UserSettings {
  discoverRegion?: string;
  streamingRegion?: string;
  originalLanguage?: string;
  locale?: string;
  notificationTypes: Partial<NotificationAgentTypes>;
  watchlistSyncMovies?: boolean;
  watchlistSyncTv?: boolean;
  autoCompleteSkippedEpisodeEndings?: boolean;
  autoCompleteSkippedEpisodeThreshold?: number;
  watchAheadEpisodeCount?: number;
  showAdultContent?: boolean | null;
  servarrInterventionsSeenAt?: Date | null;
}

interface UserHookResponse {
  user?: User;
  loading: boolean;
  error: string;
  revalidate: (
    data?: User | Promise<User> | MutatorCallback<User> | undefined,
    shouldRevalidate?: boolean | undefined
  ) => Promise<User | undefined>;
  hasPermission: (
    permission: Permission | Permission[],
    options?: PermissionCheckOptions
  ) => boolean;
}

export const useUser = ({
  id,
  initialData,
}: { id?: number; initialData?: User } = {}): UserHookResponse => {
  const location = useLocation();
  const isAuthPage = /^\/(login|setup|resetpassword)(\/|$)/.test(
    `${location.pathname}${location.search}`
  );

  const {
    data,
    error,
    mutate: revalidate,
  } = useSWR<User>(id ? `/api/v1/user/${id}` : `/api/v1/auth/me`, {
    fallbackData: initialData,
    refreshInterval: !isAuthPage ? 30000 : 0,
    revalidateOnFocus: !isAuthPage,
    revalidateOnMount: !isAuthPage,
    revalidateOnReconnect: !isAuthPage,
    errorRetryInterval: 30000,
    shouldRetryOnError: false,
  });

  const checkPermission = (
    permission: Permission | Permission[],
    options?: PermissionCheckOptions
  ): boolean => {
    return hasPermission(permission, data?.permissions ?? 0, options);
  };

  return {
    user: data,
    loading: !data && !error,
    error,
    hasPermission: checkPermission,
    revalidate,
  };
};
