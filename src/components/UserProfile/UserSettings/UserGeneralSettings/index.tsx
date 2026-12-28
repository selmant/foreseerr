import { changedTargets } from '@app/utils/serviceRequestStatus';
import Badge from '@app/components/Common/Badge';
import Button from '@app/components/Common/Button';
import LoadingSpinner from '@app/components/Common/LoadingSpinner';
import PageTitle from '@app/components/Common/PageTitle';
import LanguageSelector from '@app/components/LanguageSelector';
import QuotaSelector from '@app/components/QuotaSelector';
import RegionSelector from '@app/components/RegionSelector';
import RequestTargetsEdit, {
  lacksTarget,
} from '@app/components/RequestTargetsEdit';
import { availableLanguages } from '@app/context/LanguageContext';
import {
  useHasLabelledServices,
  useVersionNames,
} from '@app/hooks/useLabelledServices';
import useLocale from '@app/hooks/useLocale';
import useRouteQuery from '@app/hooks/useRouteQuery';
import useSettings from '@app/hooks/useSettings';
import useToasts from '@app/hooks/useToasts';
import { Permission, UserType, useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import ErrorPage from '@app/pages/_error';
import defineMessages from '@app/utils/defineMessages';
import { STANDARD_ONLY } from '@app/utils/serviceRequestStatus';
import { ArrowDownOnSquareIcon } from '@heroicons/react/24/outline';
import { ApiErrorCode } from '@shared/constants/error';
import { MediaServerType } from '@shared/constants/server';
import type { UserSettingsGeneralResponse } from '@shared/interfaces/api/userSettingsInterfaces';
import type { MainSettings } from '@shared/lib/settings';
import type { AvailableLocale } from '@shared/types/languages';
import axios from 'axios';
import { Field, Form, Formik } from 'formik';
import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import useSWR, { mutate } from 'swr';
import validator from 'validator';
import * as Yup from 'yup';

const messages = defineMessages(
  'components.UserProfile.UserSettings.UserGeneralSettings',
  {
    general: 'General',
    generalsettings: 'General Settings',
    displayName: 'Display Name',
    email: 'Email',
    save: 'Save Changes',
    saving: 'Saving…',
    mediaServerUser: '{mediaServerName} User',
    accounttype: 'Account Type',
    plexuser: 'Plex User',
    localuser: 'Local User',
    role: 'Role',
    owner: 'Owner',
    admin: 'Admin',
    user: 'User',
    toastSettingsSuccess: 'Settings saved successfully!',
    toastSettingsFailure: 'Something went wrong while saving settings.',
    toastSettingsFailureEmail: 'This email is already taken!',
    toastSettingsFailureEmailEmpty:
      'Another user already has this username. You must set an email',
    region: 'Discover Region',
    regionTip: 'Filter content by regional availability',
    discoverRegion: 'Discover Region',
    discoverRegionTip: 'Filter content by regional availability',
    originallanguage: 'Discover Language',
    originallanguageTip: 'Filter content by original language',
    streamingRegion: 'Streaming Region',
    streamingRegionTip: 'Show streaming sites by regional availability',
    movierequestlimit: 'Movie Request Limit',
    seriesrequestlimit: 'Series Request Limit',
    enableOverride: 'Override Global Limit',
    requestTargetsTip:
      'The request button asks for each selected version that is still missing',
    overrideRequestTargets: 'Override Default',
    applanguage: 'Display Language',
    languageDefault: 'Default ({language})',
    validationemailrequired: 'Email required',
    validationemailformat: 'Valid email required',
    plexwatchlistsyncmovies: 'Auto-Request Movies',
    plexwatchlistsyncmoviestip:
      'Automatically request movies on your <PlexWatchlistSupportLink>Plex Watchlist</PlexWatchlistSupportLink>',
    plexwatchlistsyncseries: 'Auto-Request Series',
    plexwatchlistsyncseriestip:
      'Automatically request series on your <PlexWatchlistSupportLink>Plex Watchlist</PlexWatchlistSupportLink>',
    autoCompleteSkippedEpisodeEndings: 'Auto-Complete Skipped Episode Endings',
    libraryPlayback: 'Library Playback',
    playVersion: 'Version to Play First',
    playVersionTip:
      'For titles with several versions. A version you have started resumes, and the menu beside the play button has the others.',
    playVersionLibrary: 'As the library orders them',
    autoCompleteSkippedEpisodeEndingsTip:
      'When you have started a later episode, leftover paused episodes at or above the minimum progress are marked watched in both Jellyfin and Trakt the next time Library loads.',
    autoCompleteSkippedEpisodeEndingsWarning:
      'This changes your watch history in both services and requires linked Jellyfin and Trakt accounts.',
    autoCompleteSkippedEpisodeThreshold: 'Minimum Leftover Progress',
    autoCompleteSkippedEpisodeThresholdTip:
      'Only leftovers at this percentage or higher are auto-completed.',
    validationSkippedEpisodeThreshold: 'Enter a whole number from 1 to 100.',
    watchAheadEpisodeCount: 'Watch Ahead Episode Buffer',
    watchAheadEpisodeCountTip:
      'Default number of unwatched episodes to keep requested when you choose Watch Ahead on a series. You can override this per request.',
    validationWatchAheadEpisodeCount: 'Enter a whole number from 1 to 50.',
    showAdultContent: 'Show Adult Content',
    showAdultContentTip:
      'Include titles marked as adult in discover, search, person pages, recommendations, AI picks and lists from Trakt, MDBList, AniList and other providers.',
  }
);

const UserGeneralSettings = () => {
  const intl = useIntl();
  const { addToast } = useToasts();
  const { locale, setLocale } = useLocale();
  const [movieQuotaEnabled, setMovieQuotaEnabled] = useState(false);
  const [tvQuotaEnabled, setTvQuotaEnabled] = useState(false);
  const query = useRouteQuery();
  const {
    user,
    hasPermission,
    revalidate: revalidateUser,
  } = useUser({
    id: Number(query.userId),
  });
  const { user: currentUser, hasPermission: currentHasPermission } = useUser();
  const { currentSettings } = useSettings();
  const {
    data,
    error,
    mutate: revalidate,
  } = useSWR<UserSettingsGeneralResponse>(
    user ? `/api/v1/user/${user?.id}/settings/main` : null
  );

  const hasLabelledServices = useHasLabelledServices();
  const versionNames = useVersionNames();
  const canEditTargets =
    hasLabelledServices && currentHasPermission(Permission.MANAGE_USERS);
  // Only answered to an admin; others can still override the default.
  const { data: mainSettings } = useSWR<MainSettings>(
    canEditTargets && currentHasPermission(Permission.ADMIN)
      ? '/api/v1/settings/main'
      : null
  );

  const UserGeneralSettingsSchema = Yup.object().shape({
    email:
      // email is required for everybody except non-admin jellyfin users
      user?.id === 1 ||
      (user?.userType !== UserType.JELLYFIN && user?.userType !== UserType.EMBY)
        ? Yup.string()
            .test(
              'email',
              intl.formatMessage(messages.validationemailformat),
              (value) =>
                !value || validator.isEmail(value, { require_tld: false })
            )
            .required(intl.formatMessage(messages.validationemailrequired))
        : Yup.string().test(
            'email',
            intl.formatMessage(messages.validationemailformat),
            (value) =>
              !value || validator.isEmail(value, { require_tld: false })
          ),
    autoCompleteSkippedEpisodeThreshold: Yup.number()
      .transform((value, original) =>
        original === '' || original == null ? undefined : Number(original)
      )
      .when('autoCompleteSkippedEpisodeEndings', {
        is: true,
        then: (schema) =>
          schema
            .integer(
              intl.formatMessage(messages.validationSkippedEpisodeThreshold)
            )
            .min(
              1,
              intl.formatMessage(messages.validationSkippedEpisodeThreshold)
            )
            .max(
              100,
              intl.formatMessage(messages.validationSkippedEpisodeThreshold)
            )
            .required(
              intl.formatMessage(messages.validationSkippedEpisodeThreshold)
            ),
        otherwise: (schema) => schema.notRequired(),
      }),
    watchAheadEpisodeCount: Yup.number()
      .transform((value, original) =>
        original === '' || original == null ? undefined : Number(original)
      )
      .integer(intl.formatMessage(messages.validationWatchAheadEpisodeCount))
      .min(1, intl.formatMessage(messages.validationWatchAheadEpisodeCount))
      .max(50, intl.formatMessage(messages.validationWatchAheadEpisodeCount))
      .required(intl.formatMessage(messages.validationWatchAheadEpisodeCount)),
  });

  useEffect(() => {
    setMovieQuotaEnabled(
      data?.movieQuotaLimit != undefined && data?.movieQuotaDays != undefined
    );
    setTvQuotaEnabled(
      data?.tvQuotaLimit != undefined && data?.tvQuotaDays != undefined
    );
  }, [data]);

  if (!data && !error) {
    return <LoadingSpinner />;
  }

  if (!data) {
    return <ErrorPage statusCode={500} />;
  }

  const canChooseVersion =
    data.playVersion !== undefined &&
    currentSettings.mediaServerType === MediaServerType.JELLYFIN;

  return (
    <>
      <PageTitle
        title={[
          intl.formatMessage(messages.general),
          intl.formatMessage(globalMessages.usersettings),
        ]}
      />
      <div className="mb-6">
        <h3 className="heading">
          {intl.formatMessage(messages.generalsettings)}
        </h3>
      </div>
      <Formik
        initialValues={{
          displayName: data?.username !== user?.email ? data?.username : '',
          email: data?.email?.includes('@') ? data.email : '',
          locale: data?.locale,
          discoverRegion: data?.discoverRegion,
          streamingRegion: data?.streamingRegion,
          originalLanguage: data?.originalLanguage,
          movieQuotaLimit: data?.movieQuotaLimit,
          movieQuotaDays: data?.movieQuotaDays,
          tvQuotaLimit: data?.tvQuotaLimit,
          tvQuotaDays: data?.tvQuotaDays,
          watchlistSyncMovies: data?.watchlistSyncMovies,
          watchlistSyncTv: data?.watchlistSyncTv,
          autoCompleteSkippedEpisodeEndings:
            data?.autoCompleteSkippedEpisodeEndings === true,
          autoCompleteSkippedEpisodeThreshold:
            data?.autoCompleteSkippedEpisodeThreshold ?? 50,
          watchAheadEpisodeCount: data?.watchAheadEpisodeCount ?? 10,
          showAdultContent: data?.showAdultContent === true,
          playVersion: data?.playVersion ?? '',
          requestTargets: {
            movie: data?.requestTargets?.movie ?? null,
            tv: data?.requestTargets?.tv ?? null,
          },
        }}
        validationSchema={UserGeneralSettingsSchema}
        enableReinitialize
        onSubmit={async (values) => {
          try {
            await axios.post(`/api/v1/user/${user?.id}/settings/main`, {
              username: values.displayName,
              email:
                values.email || user?.jellyfinUsername || user?.plexUsername,
              locale: values.locale,
              discoverRegion: values.discoverRegion,
              streamingRegion: values.streamingRegion,
              originalLanguage: values.originalLanguage,
              movieQuotaLimit: movieQuotaEnabled
                ? values.movieQuotaLimit
                : null,
              movieQuotaDays: movieQuotaEnabled ? values.movieQuotaDays : null,
              tvQuotaLimit: tvQuotaEnabled ? values.tvQuotaLimit : null,
              tvQuotaDays: tvQuotaEnabled ? values.tvQuotaDays : null,
              watchlistSyncMovies: values.watchlistSyncMovies,
              watchlistSyncTv: values.watchlistSyncTv,
              autoCompleteSkippedEpisodeEndings:
                values.autoCompleteSkippedEpisodeEndings,
              autoCompleteSkippedEpisodeThreshold: Number(
                values.autoCompleteSkippedEpisodeThreshold
              ),
              watchAheadEpisodeCount: Number(values.watchAheadEpisodeCount),
              showAdultContent: values.showAdultContent,
              playVersion: canChooseVersion
                ? values.playVersion || null
                : undefined,
              requestTargets: canEditTargets
                ? changedTargets(
                    {
                      movie: data?.requestTargets?.movie ?? null,
                      tv: data?.requestTargets?.tv ?? null,
                    },
                    values.requestTargets
                  )
                : undefined,
            });
            if (canEditTargets && currentUser?.id === user?.id) {
              mutate('/api/v1/auth/me');
            }
            if (canChooseVersion && currentUser?.id === user?.id) {
              // The library answers in the order that was chosen.
              mutate(
                (key) =>
                  typeof key === 'string' && key.startsWith('/api/v1/library/')
              );
            }

            if (currentUser?.id === user?.id && setLocale) {
              setLocale(
                (values.locale
                  ? values.locale
                  : currentSettings.locale) as AvailableLocale
              );
            }

            addToast(intl.formatMessage(messages.toastSettingsSuccess), {
              autoDismiss: true,
              appearance: 'success',
            });
          } catch (e) {
            if (e?.response?.data?.message === ApiErrorCode.InvalidEmail) {
              if (values.email) {
                addToast(
                  intl.formatMessage(messages.toastSettingsFailureEmail),
                  {
                    autoDismiss: true,
                    appearance: 'error',
                  }
                );
              } else {
                addToast(
                  intl.formatMessage(messages.toastSettingsFailureEmailEmpty),
                  {
                    autoDismiss: true,
                    appearance: 'error',
                  }
                );
              }
            } else {
              addToast(intl.formatMessage(messages.toastSettingsFailure), {
                autoDismiss: true,
                appearance: 'error',
              });
            }
          } finally {
            revalidate();
            revalidateUser();
          }
        }}
      >
        {({
          errors,
          touched,
          isSubmitting,
          isValid,
          values,
          setFieldValue,
        }) => {
          return (
            <Form className="section">
              <div className="form-row">
                <label className="text-label">
                  {intl.formatMessage(messages.accounttype)}
                </label>
                <div className="mb-1 text-sm font-medium leading-5 text-gray-400 sm:mt-2">
                  <div className="flex max-w-lg items-center">
                    {user?.userType === UserType.PLEX ? (
                      <Badge badgeType="warning">
                        {intl.formatMessage(messages.plexuser)}
                      </Badge>
                    ) : user?.userType === UserType.LOCAL ? (
                      <Badge badgeType="default">
                        {intl.formatMessage(messages.localuser)}
                      </Badge>
                    ) : user?.userType === UserType.EMBY ? (
                      <Badge badgeType="success">
                        {intl.formatMessage(messages.mediaServerUser, {
                          mediaServerName: 'Emby',
                        })}
                      </Badge>
                    ) : user?.userType === UserType.JELLYFIN ? (
                      <Badge badgeType="default">
                        {intl.formatMessage(messages.mediaServerUser, {
                          mediaServerName: 'Jellyfin',
                        })}
                      </Badge>
                    ) : null}
                  </div>
                </div>
              </div>
              <div className="form-row">
                <label className="text-label">
                  {intl.formatMessage(messages.role)}
                </label>
                <div className="mb-1 text-sm font-medium leading-5 text-gray-400 sm:mt-2">
                  <div className="flex max-w-lg items-center">
                    {user?.id === 1
                      ? intl.formatMessage(messages.owner)
                      : hasPermission(Permission.ADMIN)
                        ? intl.formatMessage(messages.admin)
                        : intl.formatMessage(messages.user)}
                  </div>
                </div>
              </div>
              <div className="form-row">
                <label htmlFor="displayName" className="text-label">
                  {intl.formatMessage(messages.displayName)}
                </label>
                <div className="form-input-area">
                  <div className="form-input-field">
                    <Field
                      id="displayName"
                      name="displayName"
                      type="text"
                      placeholder={
                        user?.jellyfinUsername ||
                        user?.plexUsername ||
                        user?.email
                      }
                    />
                  </div>
                  {errors.displayName &&
                    touched.displayName &&
                    typeof errors.displayName === 'string' && (
                      <div className="error">{errors.displayName}</div>
                    )}
                </div>
              </div>
              <div className="form-row">
                <label htmlFor="email" className="text-label">
                  {intl.formatMessage(messages.email)}
                  {user?.warnings.find((w) => w === 'userEmailRequired') && (
                    <span className="label-required">*</span>
                  )}
                </label>
                <div className="form-input-area">
                  <div className="form-input-field">
                    <Field
                      id="email"
                      name="email"
                      type="text"
                      placeholder="example@domain.com"
                      disabled={user?.plexUsername}
                      className={
                        user?.warnings.find((w) => w === 'userEmailRequired')
                          ? 'border-2 border-red-400 focus:border-blue-600'
                          : ''
                      }
                    />
                  </div>
                  {errors.email && touched.email && (
                    <div className="error">{errors.email}</div>
                  )}
                </div>
              </div>
              <div className="form-row">
                <label htmlFor="locale" className="text-label">
                  {intl.formatMessage(messages.applanguage)}
                </label>
                <div className="form-input-area">
                  <div className="form-input-field">
                    <Field as="select" id="locale" name="locale">
                      <option value="" lang={locale}>
                        {intl.formatMessage(messages.languageDefault, {
                          language:
                            availableLanguages[currentSettings.locale].display,
                        })}
                      </option>
                      {(
                        Object.keys(
                          availableLanguages
                        ) as (keyof typeof availableLanguages)[]
                      ).map((key) => (
                        <option
                          key={key}
                          value={availableLanguages[key].code}
                          lang={availableLanguages[key].code}
                        >
                          {availableLanguages[key].display}
                        </option>
                      ))}
                    </Field>
                  </div>
                </div>
              </div>
              <div className="form-row">
                <label htmlFor="discoverRegion" className="text-label">
                  <span>{intl.formatMessage(messages.discoverRegion)}</span>
                  <span className="label-tip">
                    {intl.formatMessage(messages.discoverRegionTip)}
                  </span>
                </label>
                <div className="form-input-area">
                  <div className="form-input-field relative z-[22]">
                    <RegionSelector
                      name="discoverRegion"
                      value={values.discoverRegion ?? ''}
                      isUserSetting
                      onChange={setFieldValue}
                    />
                  </div>
                </div>
              </div>
              <div className="form-row">
                <label htmlFor="originalLanguage" className="text-label">
                  <span>{intl.formatMessage(messages.originallanguage)}</span>
                  <span className="label-tip">
                    {intl.formatMessage(messages.originallanguageTip)}
                  </span>
                </label>
                <div className="form-input-area">
                  <div className="form-input-field relative z-[21]">
                    <LanguageSelector
                      setFieldValue={setFieldValue}
                      serverValue={currentSettings.originalLanguage}
                      value={values.originalLanguage}
                      isUserSettings
                    />
                  </div>
                </div>
              </div>
              <div className="form-row">
                <label htmlFor="streamingRegionTip" className="text-label">
                  <span>{intl.formatMessage(messages.streamingRegion)}</span>
                  <span className="label-tip">
                    {intl.formatMessage(messages.streamingRegionTip)}
                  </span>
                </label>
                <div className="form-input-area">
                  <div className="form-input-field relative z-20">
                    <RegionSelector
                      name="streamingRegion"
                      value={values.streamingRegion || ''}
                      isUserSetting
                      onChange={setFieldValue}
                      regionType="streaming"
                      disableAll
                    />
                  </div>
                </div>
              </div>
              {canEditTargets &&
                (['movie', 'tv'] as const).map((type) => {
                  const targets = values.requestTargets[type];
                  const defaultTargets =
                    mainSettings &&
                    (mainSettings.defaultRequestTargets?.[type] ??
                      STANDARD_ONLY);
                  const setTargets = (next: typeof targets) =>
                    setFieldValue(`requestTargets.${type}`, next);
                  return (
                    <RequestTargetsEdit
                      key={type}
                      type={type}
                      tip={intl.formatMessage(messages.requestTargetsTip)}
                      value={targets ?? defaultTargets}
                      onChange={setTargets}
                      disabled={targets === null}
                    >
                      <div className="mb-4 flex items-center">
                        <input
                          type="checkbox"
                          id={`override-targets-${type}`}
                          checked={targets !== null}
                          onChange={() =>
                            setTargets(
                              targets === null
                                ? (defaultTargets ?? STANDARD_ONLY)
                                : null
                            )
                          }
                        />
                        <label
                          htmlFor={`override-targets-${type}`}
                          className="mb-0 ml-2 font-normal text-gray-300"
                        >
                          {intl.formatMessage(messages.overrideRequestTargets)}
                        </label>
                      </div>
                    </RequestTargetsEdit>
                  );
                })}
              {currentHasPermission(Permission.MANAGE_USERS) &&
                !hasPermission(Permission.MANAGE_USERS) && (
                  <>
                    <div className="form-row">
                      <label htmlFor="movieQuotaLimit" className="text-label">
                        <span>
                          {intl.formatMessage(messages.movierequestlimit)}
                        </span>
                      </label>
                      <div className="form-input-area">
                        <div className="flex flex-col">
                          <div className="mb-4 flex items-center">
                            <input
                              type="checkbox"
                              checked={movieQuotaEnabled}
                              onChange={() => setMovieQuotaEnabled((s) => !s)}
                            />
                            <span className="ml-2 text-gray-300">
                              {intl.formatMessage(messages.enableOverride)}
                            </span>
                          </div>
                          <QuotaSelector
                            isDisabled={!movieQuotaEnabled}
                            dayFieldName="movieQuotaDays"
                            limitFieldName="movieQuotaLimit"
                            mediaType="movie"
                            onChange={setFieldValue}
                            defaultDays={values.movieQuotaDays}
                            defaultLimit={values.movieQuotaLimit}
                            dayOverride={
                              !movieQuotaEnabled
                                ? data?.globalMovieQuotaDays
                                : undefined
                            }
                            limitOverride={
                              !movieQuotaEnabled
                                ? data?.globalMovieQuotaLimit
                                : undefined
                            }
                          />
                        </div>
                      </div>
                    </div>
                    <div className="form-row">
                      <label htmlFor="tvQuotaLimit" className="text-label">
                        <span>
                          {intl.formatMessage(messages.seriesrequestlimit)}
                        </span>
                      </label>
                      <div className="form-input-area">
                        <div className="flex flex-col">
                          <div className="mb-4 flex items-center">
                            <input
                              type="checkbox"
                              checked={tvQuotaEnabled}
                              onChange={() => setTvQuotaEnabled((s) => !s)}
                            />
                            <span className="ml-2 text-gray-300">
                              {intl.formatMessage(messages.enableOverride)}
                            </span>
                          </div>
                          <QuotaSelector
                            isDisabled={!tvQuotaEnabled}
                            dayFieldName="tvQuotaDays"
                            limitFieldName="tvQuotaLimit"
                            mediaType="tv"
                            onChange={setFieldValue}
                            defaultDays={values.tvQuotaDays}
                            defaultLimit={values.tvQuotaLimit}
                            dayOverride={
                              !tvQuotaEnabled
                                ? data?.globalTvQuotaDays
                                : undefined
                            }
                            limitOverride={
                              !tvQuotaEnabled
                                ? data?.globalTvQuotaLimit
                                : undefined
                            }
                          />
                        </div>
                      </div>
                    </div>
                  </>
                )}
              {hasPermission(
                [Permission.AUTO_REQUEST, Permission.AUTO_REQUEST_MOVIE],
                { type: 'or' }
              ) &&
                user?.userType === UserType.PLEX && (
                  <div className="form-row">
                    <label
                      htmlFor="watchlistSyncMovies"
                      className="checkbox-label"
                    >
                      <span>
                        {intl.formatMessage(messages.plexwatchlistsyncmovies)}
                      </span>
                      <span className="label-tip">
                        {intl.formatMessage(
                          messages.plexwatchlistsyncmoviestip,
                          {
                            PlexWatchlistSupportLink: (
                              msg: React.ReactNode
                            ) => (
                              <a
                                href="https://support.plex.tv/articles/universal-watchlist/"
                                className="text-white transition duration-300 hover:underline"
                                target="_blank"
                                rel="noreferrer"
                              >
                                {msg}
                              </a>
                            ),
                          }
                        )}
                      </span>
                    </label>
                    <div className="form-input-area">
                      <Field
                        type="checkbox"
                        id="watchlistSyncMovies"
                        name="watchlistSyncMovies"
                        onChange={() => {
                          setFieldValue(
                            'watchlistSyncMovies',
                            !values.watchlistSyncMovies
                          );
                        }}
                      />
                    </div>
                  </div>
                )}
              {hasPermission(
                [Permission.AUTO_REQUEST, Permission.AUTO_REQUEST_TV],
                { type: 'or' }
              ) &&
                user?.userType === UserType.PLEX && (
                  <div className="form-row">
                    <label htmlFor="watchlistSyncTv" className="checkbox-label">
                      <span>
                        {intl.formatMessage(messages.plexwatchlistsyncseries)}
                      </span>
                      <span className="label-tip">
                        {intl.formatMessage(
                          messages.plexwatchlistsyncseriestip,
                          {
                            PlexWatchlistSupportLink: (
                              msg: React.ReactNode
                            ) => (
                              <a
                                href="https://support.plex.tv/articles/universal-watchlist/"
                                className="text-white transition duration-300 hover:underline"
                                target="_blank"
                                rel="noreferrer"
                              >
                                {msg}
                              </a>
                            ),
                          }
                        )}
                      </span>
                    </label>
                    <div className="form-input-area">
                      <Field
                        type="checkbox"
                        id="watchlistSyncTv"
                        name="watchlistSyncTv"
                        onChange={() => {
                          setFieldValue(
                            'watchlistSyncTv',
                            !values.watchlistSyncTv
                          );
                        }}
                      />
                    </div>
                  </div>
                )}
              <div className="form-row">
                <label htmlFor="showAdultContent" className="checkbox-label">
                  <span>{intl.formatMessage(messages.showAdultContent)}</span>
                  <span className="label-tip">
                    {intl.formatMessage(messages.showAdultContentTip)}
                  </span>
                </label>
                <div className="form-input-area">
                  <Field
                    type="checkbox"
                    id="showAdultContent"
                    name="showAdultContent"
                    onChange={() =>
                      setFieldValue(
                        'showAdultContent',
                        !values.showAdultContent
                      )
                    }
                  />
                </div>
              </div>
              <div id="watch-ahead" className="form-row scroll-mt-24">
                <label htmlFor="watchAheadEpisodeCount" className="text-label">
                  <span>
                    {intl.formatMessage(messages.watchAheadEpisodeCount)}
                  </span>
                  <span className="label-tip">
                    {intl.formatMessage(messages.watchAheadEpisodeCountTip)}
                  </span>
                </label>
                <div className="form-input-area">
                  <div className="form-input-field max-w-fit">
                    <Field
                      id="watchAheadEpisodeCount"
                      name="watchAheadEpisodeCount"
                      type="text"
                      inputMode="numeric"
                      className="short"
                    />
                  </div>
                  {errors.watchAheadEpisodeCount &&
                    touched.watchAheadEpisodeCount &&
                    typeof errors.watchAheadEpisodeCount === 'string' && (
                      <div className="error">
                        {errors.watchAheadEpisodeCount}
                      </div>
                    )}
                </div>
              </div>
              <div className="mb-6 mt-10">
                <h3 className="heading">
                  {intl.formatMessage(messages.libraryPlayback)}
                </h3>
              </div>
              {canChooseVersion && (
                <div className="form-row">
                  <label htmlFor="playVersion" className="text-label">
                    <span>{intl.formatMessage(messages.playVersion)}</span>
                    <span className="label-tip">
                      {intl.formatMessage(messages.playVersionTip)}
                    </span>
                  </label>
                  <div className="form-input-area">
                    <div className="form-input-field">
                      <Field as="select" id="playVersion" name="playVersion">
                        <option value="">
                          {intl.formatMessage(messages.playVersionLibrary)}
                        </option>
                        <option value="standard">
                          {intl.formatMessage(globalMessages.standardversion)}
                        </option>
                        {versionNames.map((name) => (
                          <option key={name} value={name}>
                            {name}
                          </option>
                        ))}
                      </Field>
                    </div>
                  </div>
                </div>
              )}
              <div className="form-row">
                <label
                  htmlFor="autoCompleteSkippedEpisodeEndings"
                  className="checkbox-label"
                >
                  <span>
                    {intl.formatMessage(
                      messages.autoCompleteSkippedEpisodeEndings
                    )}
                  </span>
                  <span className="label-tip">
                    {intl.formatMessage(
                      messages.autoCompleteSkippedEpisodeEndingsTip
                    )}
                  </span>
                  <span className="mt-1 block text-sm text-yellow-500">
                    {intl.formatMessage(
                      messages.autoCompleteSkippedEpisodeEndingsWarning
                    )}
                  </span>
                </label>
                <div className="form-input-area">
                  <Field
                    type="checkbox"
                    id="autoCompleteSkippedEpisodeEndings"
                    name="autoCompleteSkippedEpisodeEndings"
                    onChange={() =>
                      setFieldValue(
                        'autoCompleteSkippedEpisodeEndings',
                        !values.autoCompleteSkippedEpisodeEndings
                      )
                    }
                  />
                </div>
              </div>
              <div
                className={`ml-4 mr-2 border-l border-gray-700 pl-4 ${
                  values.autoCompleteSkippedEpisodeEndings
                    ? ''
                    : 'pointer-events-none opacity-50'
                }`}
                aria-disabled={!values.autoCompleteSkippedEpisodeEndings}
              >
                <div className="form-row">
                  <label
                    htmlFor="autoCompleteSkippedEpisodeThreshold"
                    className="text-label"
                  >
                    <span>
                      {intl.formatMessage(
                        messages.autoCompleteSkippedEpisodeThreshold
                      )}
                    </span>
                    <span className="label-tip">
                      {intl.formatMessage(
                        messages.autoCompleteSkippedEpisodeThresholdTip
                      )}
                    </span>
                  </label>
                  <div className="form-input-area">
                    <div className="form-input-field max-w-fit">
                      <Field
                        id="autoCompleteSkippedEpisodeThreshold"
                        name="autoCompleteSkippedEpisodeThreshold"
                        type="text"
                        inputMode="numeric"
                        className="short rounded-l-only"
                        placeholder={50}
                        disabled={!values.autoCompleteSkippedEpisodeEndings}
                      />
                      <span
                        aria-hidden="true"
                        className="inline-flex cursor-default items-center rounded-r-md border border-l-0 border-gray-500 bg-gray-800 px-3 text-gray-100 sm:text-sm"
                      >
                        %
                      </span>
                    </div>
                    {errors.autoCompleteSkippedEpisodeThreshold &&
                      touched.autoCompleteSkippedEpisodeThreshold &&
                      typeof errors.autoCompleteSkippedEpisodeThreshold ===
                        'string' && (
                        <div className="error">
                          {errors.autoCompleteSkippedEpisodeThreshold}
                        </div>
                      )}
                  </div>
                </div>
              </div>
              <div className="actions">
                <div className="flex justify-end">
                  <span className="ml-3 inline-flex rounded-md shadow-sm">
                    <Button
                      buttonType="primary"
                      type="submit"
                      disabled={
                        isSubmitting ||
                        !isValid ||
                        Object.values(values.requestTargets).some(lacksTarget)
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
    </>
  );
};

export default UserGeneralSettings;
