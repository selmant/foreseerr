import { changedTargets } from '@app/utils/serviceRequestStatus';
import Alert from '@app/components/Common/Alert';
import Button from '@app/components/Common/Button';
import LabeledCheckbox from '@app/components/Common/LabeledCheckbox';
import LoadingSpinner from '@app/components/Common/LoadingSpinner';
import PageTitle from '@app/components/Common/PageTitle';
import PermissionEdit from '@app/components/PermissionEdit';
import QuotaSelector from '@app/components/QuotaSelector';
import RequestTargetsEdit, {
  lacksTarget,
} from '@app/components/RequestTargetsEdit';
import { useHasLabelledServices } from '@app/hooks/useLabelledServices';
import useSettings from '@app/hooks/useSettings';
import useToasts from '@app/hooks/useToasts';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { STANDARD_ONLY } from '@app/utils/serviceRequestStatus';
import { ArrowDownOnSquareIcon } from '@heroicons/react/24/outline';
import { MediaServerType } from '@shared/constants/server';
import type { MainSettings } from '@shared/lib/settings';
import axios from 'axios';
import { Field, Form, Formik } from 'formik';
import { useIntl } from 'react-intl';
import useSWR, { mutate } from 'swr';
import * as yup from 'yup';

const messages = defineMessages('components.Settings.SettingsUsers', {
  users: 'Users',
  userSettings: 'User Settings',
  userSettingsDescription: 'Configure global and default user settings.',
  toastSettingsSuccess: 'User settings saved successfully!',
  toastSettingsFailure: 'Something went wrong while saving settings.',
  loginMethods: 'Login Methods',
  loginMethodsTip: 'Configure login methods for users.',
  localLogin: 'Enable Local Sign-In',
  localLoginTip:
    'Allow users to sign in using their email address and password',
  mediaServerLogin: 'Enable {mediaServerName} Sign-In',
  mediaServerLoginTip:
    'Allow users to sign in using their {mediaServerName} account',
  atLeastOneAuth: 'At least one authentication method must be selected.',
  newPlexLogin: 'Enable New {mediaServerName} Sign-In',
  newPlexLoginTip:
    'Allow {mediaServerName} users to sign in without first being imported',
  pluginNewLoginTip:
    'Allow Jellyfin users to open Foreseerr from Jellyfin without first being imported',
  movieRequestLimitLabel: 'Global Movie Request Limit',
  tvRequestLimitLabel: 'Global Series Request Limit',
  defaultPermissions: 'Default Permissions',
  defaultPermissionsTip: 'Initial permissions assigned to new users',
  defaultRequestTargetsTip:
    'Applies to new users and to users without a setting of their own',
  disabledMediaServerLoginWarning:
    'Some users may not have a {applicationTitle} password set. Disabling {mediaServerName} sign-in could lock them out. Affected users will need to set a password from their profile or via a password reset link.',
});

const SettingsUsers = () => {
  const { addToast } = useToasts();
  const intl = useIntl();
  const hasLabelledServices = useHasLabelledServices();
  const {
    data,
    error,
    mutate: revalidate,
  } = useSWR<MainSettings>('/api/v1/settings/main');
  const settings = useSettings();

  const schema = yup
    .object()
    .shape({
      localLogin: yup.boolean(),
      mediaServerLogin: yup.boolean(),
    })
    .test({
      name: 'atLeastOneAuth',
      test: function (values) {
        const isValid = (
          ['localLogin', 'mediaServerLogin'] as (keyof typeof values)[]
        ).some((field) => !!values[field]);

        if (isValid) return true;
        return this.createError({
          path: 'localLogin | mediaServerLogin',
          message: intl.formatMessage(messages.atLeastOneAuth),
        });
      },
    });

  if (!data && !error) {
    return <LoadingSpinner />;
  }

  const mediaServerFormatValues = {
    mediaServerName:
      settings.currentSettings.mediaServerType === MediaServerType.JELLYFIN
        ? 'Jellyfin'
        : settings.currentSettings.mediaServerType === MediaServerType.EMBY
          ? 'Emby'
          : settings.currentSettings.mediaServerType === MediaServerType.PLEX
            ? 'Plex'
            : undefined,
  };

  return (
    <>
      <PageTitle
        title={[
          intl.formatMessage(messages.users),
          intl.formatMessage(globalMessages.settings),
        ]}
      />
      <div className="mb-6">
        <h3 className="heading">{intl.formatMessage(messages.userSettings)}</h3>
        <p className="description">
          {intl.formatMessage(messages.userSettingsDescription)}
        </p>
      </div>
      <div className="section">
        <Formik
          initialValues={{
            localLogin: data?.localLogin,
            mediaServerLogin: data?.mediaServerLogin,
            newPlexLogin: data?.newPlexLogin,
            movieQuotaLimit: data?.defaultQuotas.movie.quotaLimit ?? 0,
            movieQuotaDays: data?.defaultQuotas.movie.quotaDays ?? 7,
            tvQuotaLimit: data?.defaultQuotas.tv.quotaLimit ?? 0,
            tvQuotaDays: data?.defaultQuotas.tv.quotaDays ?? 7,
            defaultPermissions: data?.defaultPermissions ?? 0,
            defaultRequestTargets: {
              movie: data?.defaultRequestTargets?.movie ?? STANDARD_ONLY,
              tv: data?.defaultRequestTargets?.tv ?? STANDARD_ONLY,
            },
          }}
          validationSchema={schema}
          enableReinitialize
          onSubmit={async (values) => {
            try {
              await axios.post('/api/v1/settings/main', {
                localLogin: values.localLogin,
                mediaServerLogin: values.mediaServerLogin,
                newPlexLogin: values.newPlexLogin,
                defaultQuotas: {
                  movie: {
                    quotaLimit: values.movieQuotaLimit,
                    quotaDays: values.movieQuotaDays,
                  },
                  tv: {
                    quotaLimit: values.tvQuotaLimit,
                    quotaDays: values.tvQuotaDays,
                  },
                },
                defaultPermissions: values.defaultPermissions,
                // Nothing to choose, and nothing to store, without a
                // labelled server.
                defaultRequestTargets: hasLabelledServices
                  ? changedTargets(
                      {
                        movie:
                          data?.defaultRequestTargets?.movie ?? STANDARD_ONLY,
                        tv: data?.defaultRequestTargets?.tv ?? STANDARD_ONLY,
                      },
                      values.defaultRequestTargets
                    )
                  : undefined,
              });
              mutate('/api/v1/settings/public');
              if (hasLabelledServices) {
                mutate('/api/v1/auth/me');
              }

              addToast(intl.formatMessage(messages.toastSettingsSuccess), {
                autoDismiss: true,
                appearance: 'success',
              });
            } catch {
              addToast(intl.formatMessage(messages.toastSettingsFailure), {
                autoDismiss: true,
                appearance: 'error',
              });
            } finally {
              revalidate();
            }
          }}
        >
          {({ isSubmitting, isValid, values, errors, setFieldValue }) => {
            return (
              <Form className="section">
                {/* The plugin signs everyone in through Jellyfin. */}
                {!settings.currentSettings.pluginMode && (
                  <div
                    role="group"
                    aria-labelledby="group-label"
                    className="form-group"
                  >
                    <div className="form-row">
                      <span id="group-label" className="group-label">
                        {intl.formatMessage(messages.loginMethods)}
                        <span className="label-tip">
                          {intl.formatMessage(messages.loginMethodsTip)}
                        </span>
                        {'localLogin | mediaServerLogin' in errors && (
                          <span className="error">
                            {errors['localLogin | mediaServerLogin'] as string}
                          </span>
                        )}
                      </span>

                      <div className="form-input-area max-w-lg">
                        <LabeledCheckbox
                          id="localLogin"
                          label={intl.formatMessage(messages.localLogin)}
                          description={intl.formatMessage(
                            messages.localLoginTip,
                            mediaServerFormatValues
                          )}
                          onChange={() =>
                            setFieldValue('localLogin', !values.localLogin)
                          }
                        />
                        <LabeledCheckbox
                          id="mediaServerLogin"
                          className="mt-4"
                          label={intl.formatMessage(
                            messages.mediaServerLogin,
                            mediaServerFormatValues
                          )}
                          description={intl.formatMessage(
                            messages.mediaServerLoginTip,
                            mediaServerFormatValues
                          )}
                          onChange={() =>
                            setFieldValue(
                              'mediaServerLogin',
                              !values.mediaServerLogin
                            )
                          }
                        />
                        {!values.mediaServerLogin && values.localLogin && (
                          <div className="mt-4">
                            <Alert
                              title={intl.formatMessage(
                                messages.disabledMediaServerLoginWarning,
                                {
                                  applicationTitle:
                                    settings.currentSettings.applicationTitle,
                                  ...mediaServerFormatValues,
                                }
                              )}
                              type="warning"
                            />
                          </div>
                        )}
                      </div>
                    </div>
                  </div>
                )}

                <div className="form-row">
                  <label htmlFor="newPlexLogin" className="checkbox-label">
                    {intl.formatMessage(
                      messages.newPlexLogin,
                      mediaServerFormatValues
                    )}
                    <span className="label-tip">
                      {settings.currentSettings.pluginMode
                        ? intl.formatMessage(messages.pluginNewLoginTip)
                        : intl.formatMessage(
                            messages.newPlexLoginTip,
                            mediaServerFormatValues
                          )}
                    </span>
                  </label>
                  <div className="form-input-area">
                    <Field
                      type="checkbox"
                      id="newPlexLogin"
                      name="newPlexLogin"
                      onChange={() => {
                        setFieldValue('newPlexLogin', !values.newPlexLogin);
                      }}
                    />
                  </div>
                </div>
                <div className="form-row">
                  <label htmlFor="movieQuotaLimit" className="text-label">
                    {intl.formatMessage(messages.movieRequestLimitLabel)}
                  </label>
                  <div className="form-input-area">
                    <QuotaSelector
                      onChange={setFieldValue}
                      dayFieldName="movieQuotaDays"
                      limitFieldName="movieQuotaLimit"
                      mediaType="movie"
                      defaultDays={values.movieQuotaDays}
                      defaultLimit={values.movieQuotaLimit}
                    />
                  </div>
                </div>
                <div className="form-row">
                  <label htmlFor="tvQuotaLimit" className="text-label">
                    {intl.formatMessage(messages.tvRequestLimitLabel)}
                  </label>
                  <div className="form-input-area">
                    <QuotaSelector
                      onChange={setFieldValue}
                      dayFieldName="tvQuotaDays"
                      limitFieldName="tvQuotaLimit"
                      mediaType="tv"
                      defaultDays={values.tvQuotaDays}
                      defaultLimit={values.tvQuotaLimit}
                    />
                  </div>
                </div>
                <div
                  role="group"
                  aria-labelledby="group-label"
                  className="form-group"
                >
                  <div className="form-row">
                    <span id="group-label" className="group-label">
                      {intl.formatMessage(messages.defaultPermissions)}
                      <span className="label-tip">
                        {intl.formatMessage(messages.defaultPermissionsTip)}
                      </span>
                    </span>
                    <div className="form-input-area">
                      <div className="max-w-lg">
                        <PermissionEdit
                          currentPermission={values.defaultPermissions}
                          onUpdate={(newPermissions) =>
                            setFieldValue('defaultPermissions', newPermissions)
                          }
                        />
                      </div>
                    </div>
                  </div>
                </div>
                {(['movie', 'tv'] as const).map((type) => (
                  <RequestTargetsEdit
                    key={type}
                    type={type}
                    tip={intl.formatMessage(messages.defaultRequestTargetsTip)}
                    value={values.defaultRequestTargets[type]}
                    onChange={(targets) =>
                      setFieldValue(`defaultRequestTargets.${type}`, targets)
                    }
                  />
                ))}
                <div className="actions">
                  <div className="flex justify-end">
                    <span className="ml-3 inline-flex rounded-md shadow-sm">
                      <Button
                        buttonType="primary"
                        type="submit"
                        disabled={
                          isSubmitting ||
                          !isValid ||
                          Object.values(values.defaultRequestTargets).some(
                            lacksTarget
                          )
                        }
                      >
                        <ArrowDownOnSquareIcon />
                        <span>
                          {isSubmitting
                            ? intl.formatMessage(globalMessages.saving)
                            : intl.formatMessage(globalMessages.save)}
                        </span>
                      </Button>
                    </span>
                  </div>
                </div>
              </Form>
            );
          }}
        </Formik>
      </div>
    </>
  );
};

export default SettingsUsers;
