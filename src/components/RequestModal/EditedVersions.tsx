import { useVersionName } from '@app/hooks/useLabelledServices';
import globalMessages from '@app/i18n/globalMessages';
import { requestTarget } from '@app/utils/serviceRequestStatus';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { NonFunctionProperties } from '@shared/interfaces/api/common';
import { useIntl } from 'react-intl';

/** Names the versions a pending request is for, unless only the standard one. */
const EditedVersions = ({
  type,
  requests,
}: {
  type: 'movie' | 'tv';
  requests: NonFunctionProperties<MediaRequest>[];
}) => {
  const intl = useIntl();
  const isVersioned = requests.some((request) => request.isServiceRequest);
  const versionName = useVersionName(isVersioned ? type : undefined);

  return isVersioned ? (
    <p className="mt-2 text-sm text-gray-400">
      {intl.formatMessage(globalMessages.versions, {
        count: requests.length,
        versions: requests
          .map((request) => versionName(requestTarget(request)))
          .filter(Boolean)
          .join(', '),
      })}
    </p>
  ) : null;
};

export default EditedVersions;
