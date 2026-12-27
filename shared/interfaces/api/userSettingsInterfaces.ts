import type { RequestTarget } from '@shared/interfaces/api/requestInterfaces';
import type { NotificationAgentKey } from '@shared/lib/settings';

export interface UserSettingsGeneralResponse {
  username?: string;
  email?: string;
  locale?: string;
  discoverRegion?: string;
  streamingRegion?: string;
  originalLanguage?: string;
  movieQuotaLimit?: number;
  movieQuotaDays?: number;
  tvQuotaLimit?: number;
  tvQuotaDays?: number;
  globalMovieQuotaDays?: number;
  globalMovieQuotaLimit?: number;
  globalTvQuotaLimit?: number;
  globalTvQuotaDays?: number;
  watchlistSyncMovies?: boolean;
  watchlistSyncTv?: boolean;
  autoCompleteSkippedEpisodeEndings?: boolean;
  autoCompleteSkippedEpisodeThreshold?: number;
  watchAheadEpisodeCount?: number;
  showAdultContent?: boolean;
  /** `standard`, or the version name of a server; null plays what the library
   * puts first. Left out while no server has a version name. */
  playVersion?: string | null;
  /** Where this user's requests go; null follows the default. */
  requestTargets?: {
    movie: RequestTarget[] | null;
    tv: RequestTarget[] | null;
  };
}

export type NotificationAgentTypes = Record<NotificationAgentKey, number>;
export interface UserSettingsNotificationsResponse {
  emailEnabled?: boolean;
  pgpKey?: string;
  discordEnabled?: boolean;
  discordEnabledTypes?: number;
  discordIds?: string[];
  pushbulletAccessToken?: string;
  pushoverApplicationToken?: string;
  pushoverUserKey?: string;
  pushoverSound?: string;
  telegramEnabled?: boolean;
  telegramBotUsername?: string;
  telegramChatId?: string;
  telegramMessageThreadId?: string;
  telegramSendSilently?: boolean;
  webPushEnabled?: boolean;
  notificationTypes: Partial<NotificationAgentTypes>;
}
