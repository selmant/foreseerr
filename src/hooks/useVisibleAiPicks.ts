import useRequestTargets from '@app/hooks/useRequestTargets';
import useSettings from '@app/hooks/useSettings';
import { Permission, useUser } from '@app/hooks/useUser';
import { mainTarget, targetServer } from '@app/utils/serviceRequestStatus';
import type { AiPick, AiRun } from '@shared/interfaces/api/aiInterfaces';
import { visibleAiPicks } from '@shared/lib/aiVisibility';

/** The picks of a run that the signed-in user may see. */
const useVisibleAiPicks = (run?: AiRun | null): AiPick[] => {
  const settings = useSettings();
  const { hasPermission } = useUser();
  const movie = targetServer(mainTarget(useRequestTargets('movie')));
  const tv = targetServer(mainTarget(useRequestTargets('tv')));

  return visibleAiPicks(
    run?.result?.picks ?? [],
    settings.currentSettings,
    hasPermission([Permission.MANAGE_BLOCKLIST, Permission.VIEW_BLOCKLIST], {
      type: 'or',
    }),
    run?.request.availability,
    { movie, tv }
  );
};

export default useVisibleAiPicks;
