import Badge from '@app/components/Common/Badge';
import Button from '@app/components/Common/Button';
import LoadingSpinner from '@app/components/Common/LoadingSpinner';
import SensitiveInput from '@app/components/Common/SensitiveInput';
import LibraryItem from '@app/components/Settings/LibraryItem';
import useToasts from '@app/hooks/useToasts';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { isValidURL } from '@app/utils/urlValidationHelper';
import { ArrowDownOnSquareIcon } from '@heroicons/react/24/outline';
import { ApiErrorCode } from '@shared/constants/error';
import type { Library, SiloSettings } from '@shared/lib/settings';
import axios from 'axios';
import { Field, Formik } from 'formik';
import { useState } from 'react';
import { FormattedMessage, useIntl } from 'react-intl';
import useSWR from 'swr';
import * as Yup from 'yup';

const messages = defineMessages('components.Settings.SettingsSilo', {
  libraries: 'Silo Libraries',
  librariesDescription:
    'The libraries Foreseerr scans for titles. Click the button below if no libraries are listed.',
  syncing: 'Syncing',
  syncLibraries: 'Sync Libraries',
  syncFailedNoLibraries: 'No movie or series libraries were found',
  syncFailedConnection:
    'Unable to reach the Silo server. Check that it is running and reachable from Foreseerr.',
  syncFailed: 'Something went wrong while syncing libraries',
  toggleLibraryFailure: 'Failed to update library.',
  manualscan: 'Manual Library Scan',
  manualscanDescription:
    "Normally, this will only be run once every 24 hours. Foreseerr will check your Silo server's recently added more aggressively. If this is your first time configuring Foreseerr, a one-time full manual library scan is recommended!",
  notrunning: 'Not Running',
  progress: '{progress} of {total}',
  currentlibrary: 'Current Library: {name}',
  librariesRemaining: 'Libraries Remaining: {count}',
  startscan: 'Start Scan',
  cancelscan: 'Cancel Scan',
  tip: 'Tip',
  scanbackground:
    'Scanning will run in the background. You can continue the setup process in the meantime.',
  settings: 'Silo Settings',
  settingsDescription:
    "The address Foreseerr reaches your Silo server at, the external URL for links, and the API key Foreseerr reads Silo with. The key was created when you connected; it must belong to a Silo administrator. Foreseerr uses Silo's own API, not its Jellyfin-compatible port.",
  hostname: 'Hostname or IP Address',
  port: 'Port',
  enablessl: 'Use SSL',
  urlBase: 'URL Base',
  externalUrl: 'External URL',
  apiKey: 'API Key',
  settingsSuccess: 'Silo settings saved successfully!',
  settingsFailure: 'Something went wrong while saving Silo settings.',
  invalidurlerror: 'Unable to connect to the Silo server.',
  invalidkeyerror:
    'Silo refused the API key. It must belong to an administrator.',
  ratelimited: 'Silo is rate limiting Foreseerr. Try again in a minute.',
  validationUrl: 'You must provide a valid URL',
  validationHostnameRequired: 'You must provide a valid hostname or IP address',
  validationPortRequired: 'You must provide a valid port number',
  validationUrlTrailingSlash: 'URL must not end in a trailing slash',
  validationUrlBaseLeadingSlash: 'URL base must have a leading slash',
  validationUrlBaseTrailingSlash: 'URL base must not end in a trailing slash',
});

interface SyncStatus {
  running: boolean;
  progress: number;
  total: number;
  currentLibrary?: Library;
  libraries: Library[];
}

interface SettingsSiloProps {
  isSetupSettings?: boolean;
}

const SettingsSilo = ({ isSetupSettings }: SettingsSiloProps) => {
  const [isSyncing, setIsSyncing] = useState(false);
  const intl = useIntl();
  const { addToast } = useToasts();
  const {
    data,
    error,
    mutate: revalidate,
  } = useSWR<SiloSettings>('/api/v1/settings/silo');
  const { data: dataSync, mutate: revalidateSync } = useSWR<SyncStatus>(
    '/api/v1/settings/silo/sync',
    {
      refreshInterval: (latestData) => (latestData?.running ? 1000 : 10000),
    }
  );

  const SiloSettingsSchema = Yup.object().shape({
    hostname: Yup.string()
      .nullable()
      .required(intl.formatMessage(messages.validationHostnameRequired)),
    port: Yup.number()
      .typeError(intl.formatMessage(messages.validationPortRequired))
      .required(intl.formatMessage(messages.validationPortRequired)),
    urlBase: Yup.string()
      .test(
        'leading-slash',
        intl.formatMessage(messages.validationUrlBaseLeadingSlash),
        (value) => !value || value.startsWith('/')
      )
      .test(
        'trailing-slash',
        intl.formatMessage(messages.validationUrlBaseTrailingSlash),
        (value) => !value || !value.endsWith('/')
      ),
    externalUrl: Yup.string()
      .nullable()
      .test('valid-url', intl.formatMessage(messages.validationUrl), isValidURL)
      .test(
        'no-trailing-slash',
        intl.formatMessage(messages.validationUrlTrailingSlash),
        (value) => !value || !value.endsWith('/')
      ),
  });

  const activeLibraries =
    data?.libraries
      .filter((library) => library.enabled)
      .map((library) => library.id) ?? [];

  const toast = (message: string, appearance: 'error' | 'success') =>
    addToast(message, { autoDismiss: true, appearance });

  const syncLibraries = async () => {
    setIsSyncing(true);
    try {
      await axios.post('/api/v1/settings/silo/library/sync');
    } catch (e) {
      const code = e?.response?.data?.message;
      toast(
        intl.formatMessage(
          code === ApiErrorCode.SyncErrorNoLibraries
            ? messages.syncFailedNoLibraries
            : code === ApiErrorCode.ConnectionError
              ? messages.syncFailedConnection
              : messages.syncFailed
        ),
        'error'
      );
    } finally {
      setIsSyncing(false);
      revalidate();
    }
  };

  const scan = async (body: { start: true } | { cancel: true }) => {
    try {
      await axios.post('/api/v1/settings/silo/sync', body);
    } catch {
      toast(intl.formatMessage(messages.syncFailed), 'error');
    } finally {
      revalidateSync();
    }
  };

  const toggleLibrary = async (libraryId: string) => {
    setIsSyncing(true);
    try {
      await axios.put(`/api/v1/settings/silo/library/${libraryId}`, {
        enabled: !activeLibraries.includes(libraryId),
      });
    } catch {
      toast(intl.formatMessage(messages.toggleLibraryFailure), 'error');
    } finally {
      setIsSyncing(false);
      revalidate();
    }
  };

  if (!data && !error) {
    return <LoadingSpinner />;
  }

  return (
    <>
      <div className="mb-6">
        <h3 className="heading">{intl.formatMessage(messages.libraries)}</h3>
        <p className="description">
          {intl.formatMessage(messages.librariesDescription)}
        </p>
      </div>
      <div className="section">
        <Button onClick={() => syncLibraries()} disabled={isSyncing}>
          <svg
            className={`${isSyncing ? 'animate-spin' : ''} mr-1 h-5 w-5`}
            fill="currentColor"
            viewBox="0 0 20 20"
            xmlns="http://www.w3.org/2000/svg"
          >
            <path
              fillRule="evenodd"
              d="M4 2a1 1 0 011 1v2.101a7.002 7.002 0 0111.601 2.566 1 1 0 11-1.885.666A5.002 5.002 0 005.999 7H9a1 1 0 010 2H4a1 1 0 01-1-1V3a1 1 0 011-1zm.008 9.057a1 1 0 011.276.61A5.002 5.002 0 0014.001 13H11a1 1 0 110-2h5a1 1 0 011 1v5a1 1 0 11-2 0v-2.101a7.002 7.002 0 01-11.601-2.566 1 1 0 01.61-1.276z"
              clipRule="evenodd"
            />
          </svg>
          {intl.formatMessage(
            isSyncing ? messages.syncing : messages.syncLibraries
          )}
        </Button>
        <ul className="mt-6 grid grid-cols-1 gap-5 sm:grid-cols-2 sm:gap-6 lg:grid-cols-4">
          {data?.libraries.map((library) => (
            <LibraryItem
              name={library.name}
              isEnabled={library.enabled}
              key={`setting-library-${library.id}`}
              onToggle={() => toggleLibrary(library.id)}
            />
          ))}
        </ul>
      </div>
      <div className="mb-6 mt-10">
        <h3 className="heading">
          <FormattedMessage {...messages.manualscan} />
        </h3>
        <p className="description">
          {intl.formatMessage(messages.manualscanDescription)}
        </p>
      </div>
      <div className="section">
        <div className="rounded-md bg-gray-800 p-4">
          <div className="relative mb-6 h-8 w-full overflow-hidden rounded-full bg-gray-600">
            {dataSync?.running && (
              <div
                className="h-8 bg-indigo-600 transition-all duration-200 ease-in-out"
                style={{
                  width: `${Math.round(
                    (dataSync.progress / Math.max(dataSync.total, 1)) * 100
                  )}%`,
                }}
              />
            )}
            <div className="absolute inset-0 flex h-8 w-full items-center justify-center text-sm">
              <span>
                {dataSync?.running
                  ? intl.formatMessage(messages.progress, {
                      progress: dataSync.progress,
                      total: dataSync.total,
                    })
                  : intl.formatMessage(messages.notrunning)}
              </span>
            </div>
          </div>
          <div className="flex w-full flex-col sm:flex-row">
            {dataSync?.running && (
              <>
                {dataSync.currentLibrary && (
                  <div className="mb-2 mr-0 flex items-center sm:mb-0 sm:mr-2">
                    <Badge>
                      <FormattedMessage
                        {...messages.currentlibrary}
                        values={{ name: dataSync.currentLibrary.name }}
                      />
                    </Badge>
                  </div>
                )}
                <div className="flex items-center">
                  <Badge badgeType="warning">
                    <FormattedMessage
                      {...messages.librariesRemaining}
                      values={{
                        count: dataSync.currentLibrary
                          ? dataSync.libraries.slice(
                              dataSync.libraries.findIndex(
                                (library) =>
                                  library.id === dataSync.currentLibrary?.id
                              ) + 1
                            ).length
                          : 0,
                      }}
                    />
                  </Badge>
                </div>
              </>
            )}
            <div className="flex-1 text-right">
              {dataSync?.running ? (
                <Button
                  buttonType="danger"
                  onClick={() => scan({ cancel: true })}
                >
                  <FormattedMessage {...messages.cancelscan} />
                </Button>
              ) : (
                <Button
                  buttonType="warning"
                  onClick={() => scan({ start: true })}
                >
                  <FormattedMessage {...messages.startscan} />
                </Button>
              )}
            </div>
          </div>
        </div>
      </div>
      {isSetupSettings && (
        <div className="text-sm text-gray-500">
          <span className="mr-2">
            <Badge>{intl.formatMessage(messages.tip)}</Badge>
          </span>
          {intl.formatMessage(messages.scanbackground)}
        </div>
      )}
      <div className="mb-6 mt-10">
        <h3 className="heading">{intl.formatMessage(messages.settings)}</h3>
        <p className="description">
          {intl.formatMessage(messages.settingsDescription)}
        </p>
      </div>
      <Formik
        initialValues={{
          hostname: data?.ip ?? '',
          port: data?.port ?? 8090,
          useSsl: data?.useSsl ?? false,
          urlBase: data?.urlBase ?? '',
          externalUrl: data?.externalHostname ?? '',
          apiKey: data?.apiKey ?? '',
        }}
        enableReinitialize
        validationSchema={SiloSettingsSchema}
        onSubmit={async (values) => {
          try {
            await axios.post('/api/v1/settings/silo', {
              ip: values.hostname,
              port: Number(values.port),
              useSsl: values.useSsl,
              urlBase: values.urlBase,
              externalHostname: values.externalUrl,
              apiKey: values.apiKey,
            });
            toast(intl.formatMessage(messages.settingsSuccess), 'success');
          } catch (e) {
            const code = e?.response?.data?.message;
            toast(
              intl.formatMessage(
                code === ApiErrorCode.InvalidUrl ||
                  code === ApiErrorCode.ConnectionError
                  ? messages.invalidurlerror
                  : code === ApiErrorCode.InvalidAuthToken
                    ? messages.invalidkeyerror
                    : code === ApiErrorCode.RateLimited
                      ? messages.ratelimited
                      : messages.settingsFailure
              ),
              'error'
            );
          } finally {
            revalidate();
          }
        }}
      >
        {({
          errors,
          touched,
          values,
          setFieldValue,
          handleSubmit,
          isSubmitting,
          isValid,
        }) => (
          <form className="section" onSubmit={handleSubmit}>
            <div className="form-row">
              <label htmlFor="hostname" className="text-label">
                {intl.formatMessage(messages.hostname)}
                <span className="label-required">*</span>
              </label>
              <div className="form-input-area">
                <div className="form-input-field">
                  <span className="inline-flex cursor-default items-center rounded-l-md border border-r-0 border-gray-500 bg-gray-800 px-3 text-gray-100 sm:text-sm">
                    {values.useSsl ? 'https://' : 'http://'}
                  </span>
                  <Field
                    type="text"
                    inputMode="url"
                    id="hostname"
                    name="hostname"
                    className="rounded-r-only"
                  />
                </div>
                {errors.hostname && touched.hostname && (
                  <div className="error">{errors.hostname}</div>
                )}
              </div>
            </div>
            <div className="form-row">
              <label htmlFor="port" className="text-label">
                {intl.formatMessage(messages.port)}
                <span className="label-required">*</span>
              </label>
              <div className="form-input-area">
                <Field
                  type="text"
                  inputMode="numeric"
                  id="port"
                  name="port"
                  className="short"
                />
                {errors.port && touched.port && (
                  <div className="error">{errors.port}</div>
                )}
              </div>
            </div>
            <div className="form-row">
              <label htmlFor="useSsl" className="checkbox-label">
                {intl.formatMessage(messages.enablessl)}
              </label>
              <div className="form-input-area">
                <Field
                  type="checkbox"
                  id="useSsl"
                  name="useSsl"
                  onChange={() => {
                    setFieldValue('useSsl', !values.useSsl);
                    setFieldValue('port', values.useSsl ? 8090 : 443);
                  }}
                />
              </div>
            </div>
            <div className="form-row">
              <label htmlFor="urlBase" className="text-label">
                {intl.formatMessage(messages.urlBase)}
              </label>
              <div className="form-input-area">
                <div className="form-input-field">
                  <Field
                    type="text"
                    inputMode="url"
                    id="urlBase"
                    name="urlBase"
                  />
                </div>
                {errors.urlBase && touched.urlBase && (
                  <div className="error">{errors.urlBase}</div>
                )}
              </div>
            </div>
            <div className="form-row">
              <label htmlFor="apiKey" className="text-label">
                {intl.formatMessage(messages.apiKey)}
              </label>
              <div className="form-input-area">
                <div className="form-input-field">
                  <SensitiveInput
                    as="field"
                    type="text"
                    id="apiKey"
                    name="apiKey"
                    autoComplete="off"
                  />
                </div>
              </div>
            </div>
            <div className="form-row">
              <label htmlFor="externalUrl" className="text-label">
                {intl.formatMessage(messages.externalUrl)}
              </label>
              <div className="form-input-area">
                <div className="form-input-field">
                  <Field
                    type="text"
                    inputMode="url"
                    id="externalUrl"
                    name="externalUrl"
                  />
                </div>
                {errors.externalUrl && touched.externalUrl && (
                  <div className="error">{errors.externalUrl}</div>
                )}
              </div>
            </div>
            <div
              className={`actions ${isSetupSettings ? 'mt-0 border-0' : ''}`}
            >
              <div className="flex justify-end">
                <span className="ml-3 inline-flex rounded-md shadow-sm">
                  <Button
                    buttonType="primary"
                    type="submit"
                    disabled={isSubmitting || !isValid}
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
          </form>
        )}
      </Formik>
    </>
  );
};

export default SettingsSilo;
