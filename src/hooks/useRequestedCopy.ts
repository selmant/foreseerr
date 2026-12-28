import { useRequestServiceLabel } from '@app/hooks/useLabelledServices';
import globalMessages from '@app/i18n/globalMessages';
import { requestedCopy } from '@app/utils/serviceRequestStatus';
import type { MediaRequest } from '@shared/entity/MediaRequest';
import type { NonFunctionProperties } from '@shared/interfaces/api/common';
import { type MessageDescriptor, useIntl } from 'react-intl';

/**
 * The copy a request is for, and the name of its version. The standard one is
 * only named when told to, next to other versions.
 */
const useRequestedCopy = (
  request?: NonFunctionProperties<MediaRequest>,
  nameStandard = false
) => {
  const intl = useIntl();
  const serviceLabel = useRequestServiceLabel(request);
  const label =
    nameStandard && !request?.isServiceRequest
      ? intl.formatMessage(globalMessages.standardversion)
      : serviceLabel;

  return {
    ...(request?.media ? requestedCopy(request) : undefined),
    label,
    /** A status outside the status badge, e.g. `Failed` or `ITA: Failed`. */
    statusText: (message: MessageDescriptor) => {
      const status = intl.formatMessage(message);
      return label
        ? intl.formatMessage(globalMessages.labelledstatus, { label, status })
        : status;
    },
  };
};

export default useRequestedCopy;
