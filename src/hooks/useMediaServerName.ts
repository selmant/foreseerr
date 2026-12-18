import useSettings from '@app/hooks/useSettings';
import { mediaServerName } from '@app/utils/mediaServer';

/** The configured media server's display name ("Jellyfin", "Silo", …). */
const useMediaServerName = (): string =>
  mediaServerName(useSettings().currentSettings.mediaServerType);

export default useMediaServerName;
