import useLabelledServices, {
  useVersionName,
} from '@app/hooks/useLabelledServices';
import defineMessages from '@app/utils/defineMessages';
import type { RequestTarget } from '@shared/interfaces/api/requestInterfaces';
import { useId } from 'react';
import { useIntl } from 'react-intl';

const messages = defineMessages('components.RequestTargetsEdit', {
  movieTargets: 'Send Movie Requests To',
  tvTargets: 'Send Series Requests To',
  required: 'Select at least one version',
});

/** Whether an admin still has to pick a version before saving. */
export const lacksTarget = (targets: RequestTarget[] | null): boolean =>
  targets?.length === 0;

interface RequestTargetsEditProps {
  type: 'movie' | 'tv';
  tip: string;
  /** Undefined when it is not known, which leaves the versions out. */
  value?: RequestTarget[];
  onChange: (targets: RequestTarget[]) => void;
  disabled?: boolean;
  /** Shown above the versions. */
  children?: React.ReactNode;
}

/**
 * A form row with the versions of a title that requests go to. There is
 * nothing to choose, and no row, without a labelled server of the type.
 */
const RequestTargetsEdit = ({
  type,
  tip,
  value,
  onChange,
  disabled = false,
  children,
}: RequestTargetsEditProps) => {
  const intl = useIntl();
  const id = useId();
  const services = useLabelledServices(type);
  const versionName = useVersionName(type);
  const options: RequestTarget[] = [
    'standard',
    ...services.map((service) => service.id),
  ];

  if (services.length === 0) {
    return null;
  }

  return (
    <div role="group" aria-labelledby={`${id}-label`} className="form-row">
      <span id={`${id}-label`} className="group-label">
        {intl.formatMessage(
          type === 'movie' ? messages.movieTargets : messages.tvTargets
        )}
        <span className="label-tip">{tip}</span>
      </span>
      <div className="form-input-area">
        {children}
        {value && (
          <div className={`space-y-2 ${disabled ? 'opacity-50' : ''}`}>
            {options.map((target) => (
              <div key={target} className="flex items-center">
                <input
                  type="checkbox"
                  id={`${id}-${target}`}
                  checked={value.includes(target)}
                  disabled={disabled}
                  onChange={() =>
                    onChange(
                      options.filter(
                        (option) =>
                          value.includes(option) !== (option === target)
                      )
                    )
                  }
                />
                <label
                  htmlFor={`${id}-${target}`}
                  className="mb-0 ml-2 min-w-0 break-words font-normal text-gray-300"
                >
                  {versionName(target)}
                </label>
              </div>
            ))}
          </div>
        )}
        {!disabled && lacksTarget(value ?? null) && (
          <div role="alert" className="error">
            {intl.formatMessage(messages.required)}
          </div>
        )}
      </div>
    </div>
  );
};

export default RequestTargetsEdit;
