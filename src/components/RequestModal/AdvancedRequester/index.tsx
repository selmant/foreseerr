/* eslint-disable react-hooks/exhaustive-deps */
import CachedImage from '@app/components/Common/CachedImage';
import { SmallLoadingSpinner } from '@app/components/Common/LoadingSpinner';
import SlideCheckbox from '@app/components/Common/SlideCheckbox';
import { Transition } from '@app/components/Common/Transition';
import useToasts from '@app/hooks/useToasts';
import type { User } from '@app/hooks/useUser';
import { Permission, useUser } from '@app/hooks/useUser';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { formatBytes } from '@app/utils/numberHelpers';
import { isLabelledServer } from '@app/utils/serviceRequestStatus';
import {
  Label,
  Listbox,
  ListboxButton,
  ListboxOption,
  ListboxOptions,
} from '@headlessui/react';
import { CheckIcon, ChevronDownIcon } from '@heroicons/react/24/solid';
import type { OverrideRulesResult } from '@shared/interfaces/api/overrideRuleInterfaces';
import type {
  ServiceCommonServer,
  ServiceCommonServerWithDetails,
} from '@shared/interfaces/api/serviceInterfaces';
import type { UserResultsResponse } from '@shared/interfaces/api/userInterfaces';
import { hasPermission } from '@shared/lib/permissions';
import axios from 'axios';
import { isEqual } from 'lodash';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import Select from 'react-select';
import useSWR from 'swr';

type OptionType = {
  value: number;
  label: string;
};

const messages = defineMessages('components.RequestModal.AdvancedRequester', {
  advancedoptions: 'Advanced',
  destinationserver: 'Destination Server',
  qualityprofile: 'Quality Profile',
  rootfolder: 'Root Folder',
  animenote: '* This series is an anime.',
  default: '{name} (Default)',
  automatic: 'Automatic',
  automaticVersions: 'Automatic ({versions})',
  folder: '{path} ({space})',
  requestas: 'Request As',
  languageprofile: 'Language Profile',
  metadataLanguage: 'Metadata Language',
  serverDefaultLanguage: 'Server default ({language})',
  sonarrDefaultLanguage: 'Sonarr default ({language})',
  sonarrDefault: 'Sonarr default',
  tags: 'Tags',
  selecttags: 'Select tags',
  notagoptions: 'No tags.',
  ignoreQuotaTitle: 'Bypass User Quota',
  ignoreQuotaDescription:
    "This request will not count against the user's quota limits. Use with caution.",
});

/** The choice to name no server. */
const AUTOMATIC = 'automatic';

export type RequestOverrides = {
  server?: number;
  profile?: number;
  folder?: string;
  tags?: number[];
  language?: number;
  /** Sonarr 5: the metadata language chosen here; null leaves it to the server. */
  metadataLanguage?: number | null;
  user?: User;
  ignoreQuota?: boolean;
};

interface AdvancedRequesterProps {
  type: 'movie' | 'tv';
  /** The title the override rules are evaluated for. */
  tmdbId?: number;
  is4k: boolean;
  /** A labelled server the request is for; no other server can be chosen. */
  fixedServerId?: number;
  /**
   * Set when the backend sends the request to the requester's versions unless
   * a server is chosen here: their names, or empty when not known.
   */
  automaticVersions?: string;
  isAnime?: boolean;
  defaultOverrides?: RequestOverrides;
  requestUser?: User;
  /** The request being edited, if any. */
  requestId?: number;
  quota?: { movie: { limit?: number }; tv: { limit?: number } };
  onChange: (overrides: RequestOverrides) => void;
}

const AdvancedRequester = ({
  type,
  tmdbId,
  is4k = false,
  fixedServerId,
  automaticVersions,
  isAnime = false,
  defaultOverrides,
  requestUser,
  requestId,
  quota,
  onChange,
}: AdvancedRequesterProps) => {
  const intl = useIntl();
  const { addToast } = useToasts();
  const { user: currentUser, hasPermission: currentHasPermission } = useUser();
  const { data, error } = useSWR<ServiceCommonServer[]>(
    `/api/v1/service/${type === 'movie' ? 'radarr' : 'sonarr'}`,
    {
      refreshInterval: 0,
      refreshWhenHidden: false,
      revalidateOnFocus: false,
      revalidateOnMount: true,
    }
  );
  // Requests reach a labelled server by the settings of the requester.
  const selectableServers = (data ?? []).filter((server) =>
    fixedServerId !== undefined
      ? server.id === fixedServerId
      : server.is4k === is4k && !isLabelledServer(server)
  );
  const [selectedServer, setSelectedServer] = useState<number | null>(
    fixedServerId ??
      (defaultOverrides?.server !== undefined && defaultOverrides?.server >= 0
        ? defaultOverrides?.server
        : null)
  );
  const [isServerChosen, setIsServerChosen] = useState(false);
  // The options below belong to one server, so they need a chosen one.
  const isAutomatic = automaticVersions !== undefined && !isServerChosen;
  const [selectedProfile, setSelectedProfile] = useState<number>(
    defaultOverrides?.profile ?? -1
  );
  const [selectedFolder, setSelectedFolder] = useState<string>(
    defaultOverrides?.folder ?? ''
  );

  const [selectedLanguage, setSelectedLanguage] = useState<number>(
    defaultOverrides?.language ?? -1
  );

  // -1: no choice, the server's setting applies when the request is sent.
  const [selectedMetadataLanguage, setSelectedMetadataLanguage] =
    useState<number>(defaultOverrides?.metadataLanguage ?? -1);
  // The server whose details last set the metadata language: a choice
  // belongs to one server, as language ids differ between them.
  const metadataLanguageServer = useRef<number | null>(null);

  const [selectedTags, setSelectedTags] = useState<number[]>(
    defaultOverrides?.tags ?? []
  );

  const [ignoreQuota, setIgnoreQuota] = useState<boolean>(
    defaultOverrides?.ignoreQuota ?? false
  );
  const isIgnoreQuotaVisible =
    currentHasPermission([Permission.MANAGE_REQUESTS]) &&
    ((type === 'movie' ? quota?.movie.limit : quota?.tv.limit) ?? 0) > 0;

  const { data: serverData, isValidating } =
    useSWR<ServiceCommonServerWithDetails>(
      selectedServer !== null
        ? `/api/v1/service/${
            type === 'movie' ? 'radarr' : 'sonarr'
          }/${selectedServer}`
        : null,
      {
        refreshInterval: 0,
        refreshWhenHidden: false,
        revalidateOnFocus: false,
      }
    );

  const [selectedUser, setSelectedUser] = useState<User | null>(
    requestUser ?? null
  );
  const selectedUserId = selectedUser?.id;
  const previousSelectedUserIdRef = useRef<number | undefined>(selectedUserId);

  const { data: userData } = useSWR<UserResultsResponse>(
    currentHasPermission([Permission.MANAGE_REQUESTS, Permission.MANAGE_USERS])
      ? '/api/v1/user?take=1000&sort=displayname'
      : null
  );
  const filteredUserData = useMemo(
    () =>
      userData?.results.filter((user) =>
        hasPermission(
          is4k
            ? [
                Permission.REQUEST_4K,
                type === 'movie'
                  ? Permission.REQUEST_4K_MOVIE
                  : Permission.REQUEST_4K_TV,
              ]
            : [
                Permission.REQUEST,
                type === 'movie'
                  ? Permission.REQUEST_MOVIE
                  : Permission.REQUEST_TV,
              ],
          user.permissions,
          { type: 'or' }
        )
      ),
    [userData?.results]
  );

  useEffect(() => {
    if (filteredUserData && !requestUser) {
      const nextSelectedUser =
        filteredUserData.find((u) => u.id === currentUser?.id) ?? null;

      if (nextSelectedUser?.id !== selectedUserId) {
        setIgnoreQuota(false);
      }

      setSelectedUser(nextSelectedUser);
    }
  }, [filteredUserData]);

  useEffect(() => {
    if (fixedServerId !== undefined) {
      return;
    }

    const servers = data?.filter((server) => !isLabelledServer(server));
    let defaultServer = servers?.find(
      (server) => server.isDefault && is4k === server.is4k
    );

    if (!defaultServer && (servers ?? []).length > 0) {
      defaultServer = servers?.[0];
    }

    if (
      defaultServer &&
      defaultServer.id !== selectedServer &&
      (!defaultOverrides || defaultOverrides.server === null)
    ) {
      setSelectedServer(defaultServer.id);
    }
  }, [data]);

  useEffect(() => {
    if (serverData) {
      const defaultProfile = serverData.profiles.find(
        (profile) =>
          profile.id ===
          (isAnime && serverData.server.activeAnimeProfileId
            ? serverData.server.activeAnimeProfileId
            : serverData.server.activeProfileId)
      );
      const defaultFolder = serverData.rootFolders.find(
        (folder) =>
          folder.path ===
          (isAnime && serverData.server.activeAnimeDirectory
            ? serverData.server.activeAnimeDirectory
            : serverData.server.activeDirectory)
      );
      const defaultLanguage = serverData.languageProfiles?.find(
        (language) =>
          language.id ===
          (isAnime && serverData.server.activeAnimeLanguageProfileId
            ? serverData.server.activeAnimeLanguageProfileId
            : serverData.server.activeLanguageProfileId)
      );
      const defaultTags = isAnime
        ? serverData.server.activeAnimeTags
        : serverData.server.activeTags;

      const applyOverrides =
        defaultOverrides &&
        ((defaultOverrides.server === null && serverData.server.isDefault) ||
          defaultOverrides.server === serverData.server.id);

      if (
        defaultProfile &&
        defaultProfile.id !== selectedProfile &&
        (!applyOverrides || defaultOverrides.profile === null)
      ) {
        setSelectedProfile(defaultProfile.id);
      }

      if (
        defaultFolder &&
        defaultFolder.path !== selectedFolder &&
        (!applyOverrides || !defaultOverrides.folder)
      ) {
        setSelectedFolder(defaultFolder.path ?? '');
      }

      if (
        defaultLanguage &&
        defaultLanguage.id !== selectedLanguage &&
        (!applyOverrides || defaultOverrides.language === null)
      ) {
        setSelectedLanguage(defaultLanguage.id);
      }

      if (
        defaultTags &&
        !isEqual(defaultTags, selectedTags) &&
        (!applyOverrides || defaultOverrides.tags === null)
      ) {
        setSelectedTags(defaultTags);
      }

      if (metadataLanguageServer.current !== serverData.server.id) {
        const firstServer = metadataLanguageServer.current === null;
        metadataLanguageServer.current = serverData.server.id;
        if (!firstServer || !applyOverrides) {
          setSelectedMetadataLanguage(-1);
        }
      }
    }
  }, [serverData]);

  useEffect(() => {
    if (defaultOverrides && defaultOverrides.server != null) {
      setSelectedServer(defaultOverrides.server);
    }

    if (defaultOverrides && defaultOverrides.profile != null) {
      setSelectedProfile(defaultOverrides.profile);
    }

    if (defaultOverrides && defaultOverrides.folder) {
      setSelectedFolder(defaultOverrides.folder);
    }

    if (defaultOverrides && defaultOverrides.language != null) {
      setSelectedLanguage(defaultOverrides.language);
    }

    if (defaultOverrides && defaultOverrides.metadataLanguage != null) {
      setSelectedMetadataLanguage(defaultOverrides.metadataLanguage);
    }

    if (defaultOverrides && defaultOverrides.tags != null) {
      setSelectedTags(defaultOverrides.tags);
    }

    if (defaultOverrides && defaultOverrides.ignoreQuota != null) {
      setIgnoreQuota(defaultOverrides.ignoreQuota);
    }
  }, [
    defaultOverrides?.server,
    defaultOverrides?.folder,
    defaultOverrides?.profile,
    defaultOverrides?.language,
    defaultOverrides?.metadataLanguage,
    defaultOverrides?.tags,
    defaultOverrides?.ignoreQuota,
  ]);

  useEffect(() => {
    const selectedUserChanged =
      previousSelectedUserIdRef.current !== selectedUserId;
    previousSelectedUserIdRef.current = selectedUserId;

    if (!isIgnoreQuotaVisible || selectedUserChanged) {
      setIgnoreQuota(false);
    }
  }, [isIgnoreQuotaVisible, selectedUserId]);

  useEffect(() => {
    if (isAutomatic) {
      onChange({
        user: selectedUser ?? undefined,
        ignoreQuota: isIgnoreQuotaVisible && ignoreQuota ? true : undefined,
      });
    } else if (selectedServer !== null || selectedUser) {
      onChange({
        folder: selectedFolder !== '' ? selectedFolder : undefined,
        profile: selectedProfile !== -1 ? selectedProfile : undefined,
        server: selectedServer ?? undefined,
        user: selectedUser ?? undefined,
        language: selectedLanguage !== -1 ? selectedLanguage : undefined,
        metadataLanguage:
          selectedMetadataLanguage !== -1 ? selectedMetadataLanguage : null,
        tags: selectedTags,
        ignoreQuota: isIgnoreQuotaVisible && ignoreQuota ? true : undefined,
      });
    }
  }, [
    selectedFolder,
    selectedServer,
    selectedProfile,
    selectedUser,
    selectedLanguage,
    selectedMetadataLanguage,
    selectedTags,
    ignoreQuota,
    isIgnoreQuotaVisible,
    isAutomatic,
  ]);

  // Start from what the override rules would pick for this title, server
  // and requester, unless the request being edited already set it.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      if (tmdbId && serverData?.server.id === selectedServer) {
        try {
          const { data: override } = await axios.post<OverrideRulesResult>(
            '/api/v1/overrideRule/advancedRequest',
            {
              mediaType: type,
              is4k,
              requestUser:
                selectedUser?.id ?? requestUser?.id ?? currentUser?.id,
              tmdbId,
              tags: selectedTags.length > 0 ? selectedTags : undefined,
              serviceId: selectedServer ?? undefined,
              requestId: requestId ?? undefined,
            }
          );
          if (cancelled) {
            return;
          }
          if (!defaultOverrides?.folder && override.rootFolder) {
            setSelectedFolder(override.rootFolder);
          }
          if (!defaultOverrides?.profile && override.profileId) {
            setSelectedProfile(override.profileId);
          }
          if (
            !defaultOverrides?.tags &&
            override.tags &&
            !isEqual(override.tags, selectedTags)
          ) {
            setSelectedTags(override.tags);
          }
        } catch {
          if (cancelled) {
            return;
          }
          addToast(intl.formatMessage(globalMessages.error), {
            appearance: 'error',
            autoDismiss: true,
          });
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [
    tmdbId,
    type,
    is4k,
    serverData?.server.id,
    selectedServer,
    selectedUserId,
    requestUser?.id,
    currentUser?.id,
    requestId,
    defaultOverrides?.folder,
    defaultOverrides?.profile,
    defaultOverrides?.tags,
  ]);

  // Sonarr 5: what an empty choice means, the server's setting or else
  // Sonarr's own preferred language.
  const metadataLanguages = serverData?.metadataLanguages ?? null;
  const languageName = (id?: number | null) =>
    id ? metadataLanguages?.find((language) => language.id === id)?.name : '';
  const serverMetadataLanguage = languageName(
    (isAnime && serverData?.server.animeMetadataLanguageId) ||
      serverData?.server.metadataLanguageId
  );
  const sonarrMetadataLanguage = languageName(
    serverData?.defaultMetadataLanguageId
  );
  const noMetadataLanguageLabel = serverMetadataLanguage
    ? intl.formatMessage(messages.serverDefaultLanguage, {
        language: serverMetadataLanguage,
      })
    : sonarrMetadataLanguage
      ? intl.formatMessage(messages.sonarrDefaultLanguage, {
          language: sonarrMetadataLanguage,
        })
      : intl.formatMessage(messages.sonarrDefault);

  const resetDestination = () => {
    setIsServerChosen(false);
    if (fixedServerId !== undefined || defaultOverrides) return;
    const servers = data?.filter((server) => !isLabelledServer(server));
    const destination =
      servers?.find((server) => server.isDefault && server.is4k === is4k) ??
      servers?.[0];
    if (destination?.id !== selectedServer) {
      setSelectedServer(destination?.id ?? null);
      setSelectedProfile(-1);
      setSelectedFolder('');
      setSelectedLanguage(-1);
      setSelectedMetadataLanguage(-1);
      setSelectedTags([]);
    }
  };

  const chooseServer = (value: string) => {
    setIsServerChosen(value !== AUTOMATIC);
    if (value !== AUTOMATIC) {
      setSelectedServer(Number(value));
    } else {
      resetDestination();
    }
  };

  if (!data && !error) {
    return (
      <div className="mb-2 w-full">
        <SmallLoadingSpinner />
      </div>
    );
  }

  if (
    (!data ||
      selectedServer === null ||
      (automaticVersions === undefined &&
        selectableServers.length < 2 &&
        (!serverData ||
          (serverData.profiles.length < 2 &&
            serverData.rootFolders.length < 2 &&
            (serverData.languageProfiles ?? []).length < 2 &&
            !metadataLanguages?.length &&
            !serverData.tags?.length)))) &&
    (!selectedUser || (filteredUserData ?? []).length < 2)
  ) {
    return null;
  }

  return (
    <>
      <div className="mb-2 mt-4 flex items-center text-lg font-semibold">
        {intl.formatMessage(messages.advancedoptions)}
      </div>
      <div className="rounded-md">
        {!!data && selectedServer !== null && (
          <div className="flex flex-col md:flex-row">
            {(selectableServers.length > 1 ||
              automaticVersions !== undefined) && (
              <div className="mb-3 w-full flex-shrink-0 flex-grow last:pr-0 md:w-1/4 md:pr-4">
                <label htmlFor="server">
                  {intl.formatMessage(messages.destinationserver)}
                </label>
                <select
                  id="server"
                  name="server"
                  value={isAutomatic ? AUTOMATIC : selectedServer}
                  onChange={(e) => chooseServer(e.target.value)}
                  onBlur={(e) => chooseServer(e.target.value)}
                  className="min-h-11 border-gray-700 bg-gray-800"
                >
                  {automaticVersions !== undefined && (
                    <option value={AUTOMATIC}>
                      {automaticVersions
                        ? intl.formatMessage(messages.automaticVersions, {
                            versions: automaticVersions,
                          })
                        : intl.formatMessage(messages.automatic)}
                    </option>
                  )}
                  {selectableServers.map((server) => (
                    <option key={`server-list-${server.id}`} value={server.id}>
                      {server.isDefault
                        ? intl.formatMessage(messages.default, {
                            name: server.name,
                          })
                        : server.name}
                    </option>
                  ))}
                </select>
              </div>
            )}
            {!isAutomatic &&
              (isValidating ||
                !serverData ||
                serverData.profiles.length > 1) && (
                <div className="mb-3 w-full flex-shrink-0 flex-grow last:pr-0 md:w-1/4 md:pr-4">
                  <label htmlFor="profile">
                    {intl.formatMessage(messages.qualityprofile)}
                  </label>
                  <select
                    id="profile"
                    name="profile"
                    value={selectedProfile}
                    onChange={(e) => setSelectedProfile(Number(e.target.value))}
                    onBlur={(e) => setSelectedProfile(Number(e.target.value))}
                    className="min-h-11 border-gray-700 bg-gray-800"
                    disabled={isValidating || !serverData}
                  >
                    {(isValidating || !serverData) && (
                      <option value="">
                        {intl.formatMessage(globalMessages.loading)}
                      </option>
                    )}
                    {!isValidating &&
                      serverData &&
                      serverData.profiles
                        .toSorted((a, b) =>
                          a.name.localeCompare(b.name, intl.locale, {
                            numeric: true,
                            sensitivity: 'base',
                          })
                        )
                        .map((profile) => (
                          <option
                            key={`profile-list${profile.id}`}
                            value={profile.id}
                          >
                            {isAnime &&
                            serverData.server.activeAnimeProfileId ===
                              profile.id
                              ? intl.formatMessage(messages.default, {
                                  name: profile.name,
                                })
                              : !isAnime &&
                                  serverData.server.activeProfileId ===
                                    profile.id
                                ? intl.formatMessage(messages.default, {
                                    name: profile.name,
                                  })
                                : profile.name}
                          </option>
                        ))}
                  </select>
                </div>
              )}
            {!isAutomatic &&
              (isValidating ||
                !serverData ||
                serverData.rootFolders.length > 1) && (
                <div className="mb-3 w-full flex-shrink-0 flex-grow last:pr-0 md:w-1/4 md:pr-4">
                  <label htmlFor="folder">
                    {intl.formatMessage(messages.rootfolder)}
                  </label>
                  <select
                    id="folder"
                    name="folder"
                    value={selectedFolder}
                    onChange={(e) => setSelectedFolder(e.target.value)}
                    onBlur={(e) => setSelectedFolder(e.target.value)}
                    className="min-h-11 border-gray-700 bg-gray-800"
                    disabled={isValidating || !serverData}
                  >
                    {(isValidating || !serverData) && (
                      <option value="">
                        {intl.formatMessage(globalMessages.loading)}
                      </option>
                    )}
                    {!isValidating &&
                      serverData &&
                      serverData.rootFolders.map((folder) => (
                        <option
                          key={`folder-list${folder.id}`}
                          value={folder.path}
                        >
                          {isAnime &&
                          serverData.server.activeAnimeDirectory === folder.path
                            ? intl.formatMessage(messages.default, {
                                name: intl.formatMessage(messages.folder, {
                                  path: folder.path,
                                  space: formatBytes(folder.freeSpace ?? 0),
                                }),
                              })
                            : !isAnime &&
                                serverData.server.activeDirectory ===
                                  folder.path
                              ? intl.formatMessage(messages.default, {
                                  name: intl.formatMessage(messages.folder, {
                                    path: folder.path,
                                    space: formatBytes(folder.freeSpace ?? 0),
                                  }),
                                })
                              : intl.formatMessage(messages.folder, {
                                  path: folder.path,
                                  space: formatBytes(folder.freeSpace ?? 0),
                                })}
                        </option>
                      ))}
                  </select>
                </div>
              )}
            {type === 'tv' &&
              !isAutomatic &&
              (isValidating ||
                !serverData ||
                (serverData.languageProfiles ?? []).length > 1) && (
                <div className="mb-3 w-full flex-shrink-0 flex-grow last:pr-0 md:w-1/4 md:pr-4">
                  <label htmlFor="language">
                    {intl.formatMessage(messages.languageprofile)}
                  </label>
                  <select
                    id="language"
                    name="language"
                    value={selectedLanguage}
                    onChange={(e) =>
                      setSelectedLanguage(parseInt(e.target.value))
                    }
                    onBlur={(e) =>
                      setSelectedLanguage(parseInt(e.target.value))
                    }
                    className="min-h-11 border-gray-700 bg-gray-800"
                    disabled={isValidating || !serverData}
                  >
                    {(isValidating || !serverData) && (
                      <option value="">
                        {intl.formatMessage(globalMessages.loading)}
                      </option>
                    )}
                    {!isValidating &&
                      serverData &&
                      serverData.languageProfiles?.map((language) => (
                        <option
                          key={`folder-list${language.id}`}
                          value={language.id}
                        >
                          {isAnime &&
                          serverData.server.activeAnimeLanguageProfileId ===
                            language.id
                            ? intl.formatMessage(messages.default, {
                                name: language.name,
                              })
                            : !isAnime &&
                                serverData.server.activeLanguageProfileId ===
                                  language.id
                              ? intl.formatMessage(messages.default, {
                                  name: language.name,
                                })
                              : language.name}
                        </option>
                      ))}
                  </select>
                </div>
              )}
            {type === 'tv' &&
              !isAutomatic &&
              !isValidating &&
              serverData &&
              metadataLanguages && (
                <div className="mb-3 w-full flex-shrink-0 flex-grow last:pr-0 md:w-1/4 md:pr-4">
                  <label htmlFor="metadataLanguage">
                    {intl.formatMessage(messages.metadataLanguage)}
                  </label>
                  <select
                    id="metadataLanguage"
                    name="metadataLanguage"
                    value={selectedMetadataLanguage}
                    onChange={(e) =>
                      setSelectedMetadataLanguage(parseInt(e.target.value))
                    }
                    onBlur={(e) =>
                      setSelectedMetadataLanguage(parseInt(e.target.value))
                    }
                    className="min-h-11 border-gray-700 bg-gray-800"
                  >
                    <option value={-1}>{noMetadataLanguageLabel}</option>
                    {metadataLanguages.map((language) => (
                      <option
                        key={`metadata-language-${language.id}`}
                        value={language.id}
                      >
                        {language.name}
                      </option>
                    ))}
                  </select>
                </div>
              )}
          </div>
        )}
        {selectedServer !== null &&
          !isAutomatic &&
          (isValidating || !serverData || !!serverData?.tags?.length) && (
            <div className="mb-2">
              <label htmlFor="tags">{intl.formatMessage(messages.tags)}</label>
              <Select<OptionType, true>
                inputId="tags"
                name="tags"
                options={(serverData?.tags ?? []).map((tag) => ({
                  label: tag.label,
                  value: tag.id,
                }))}
                isMulti
                isDisabled={isValidating || !serverData}
                placeholder={
                  isValidating || !serverData
                    ? intl.formatMessage(globalMessages.loading)
                    : intl.formatMessage(messages.selecttags)
                }
                className="react-select-container react-select-container-dark [&_.react-select__control]:min-h-11"
                classNamePrefix="react-select"
                value={
                  selectedTags
                    .map((tagId) => {
                      const foundTag = serverData?.tags.find(
                        (tag) => tag.id === tagId
                      );

                      if (!foundTag) {
                        return undefined;
                      }

                      return {
                        value: foundTag.id,
                        label: foundTag.label,
                      };
                    })
                    .filter((option) => option !== undefined) as OptionType[]
                }
                onChange={(value) => {
                  setSelectedTags(value.map((option) => option.value));
                }}
                noOptionsMessage={() =>
                  intl.formatMessage(messages.notagoptions)
                }
              />
            </div>
          )}
        {isIgnoreQuotaVisible && (
          <div className="mb-2">
            <label htmlFor="ignoreQuota">
              {intl.formatMessage(messages.ignoreQuotaTitle)}
            </label>
            <div className="flex items-center justify-between">
              <p className="text-sm text-gray-400">
                {intl.formatMessage(messages.ignoreQuotaDescription)}
              </p>
              <SlideCheckbox
                checked={ignoreQuota}
                onClick={() => setIgnoreQuota(!ignoreQuota)}
              />
            </div>
          </div>
        )}
        {currentHasPermission([
          Permission.MANAGE_REQUESTS,
          Permission.MANAGE_USERS,
        ]) &&
          selectedUser &&
          (filteredUserData ?? []).length > 1 && (
            <Listbox
              as="div"
              value={selectedUser}
              onChange={(value) => {
                setIgnoreQuota(false);
                resetDestination();
                setSelectedUser(value);
              }}
              className="space-y-1"
            >
              {({ open }) => (
                <>
                  <Label>{intl.formatMessage(messages.requestas)}</Label>
                  <div className="relative">
                    <span className="inline-block w-full rounded-md shadow-sm">
                      <ListboxButton className="focus:shadow-outline-blue relative min-h-11 w-full cursor-default rounded-md border border-gray-700 bg-gray-800 py-2 pl-3 pr-10 text-left text-white transition duration-150 ease-in-out focus:border-blue-300 focus:outline-none sm:text-sm sm:leading-5">
                        <span className="flex items-center">
                          <CachedImage
                            type="avatar"
                            src={selectedUser.avatar}
                            alt=""
                            className="h-6 w-6 flex-shrink-0 rounded-full object-cover"
                            width={24}
                            height={24}
                          />
                          <span className="ml-3 block">
                            {selectedUser.displayName}
                          </span>
                          {selectedUser.displayName.toLowerCase() !==
                            selectedUser.email && (
                            <span className="ml-1 truncate text-gray-400">
                              ({selectedUser.email})
                            </span>
                          )}
                        </span>
                        <span className="pointer-events-none absolute inset-y-0 right-0 flex items-center pr-2 text-gray-500">
                          <ChevronDownIcon className="h-5 w-5" />
                        </span>
                      </ListboxButton>
                    </span>

                    <Transition
                      as="div"
                      show={open}
                      enter="transition-opacity ease-in duration-300"
                      enterFrom="opacity-0"
                      enterTo="opacity-100"
                      leave="transition-opacity ease-in duration-100"
                      leaveFrom="opacity-100"
                      leaveTo="opacity-0"
                      className="mt-1 w-full rounded-md border border-gray-700 bg-gray-800 shadow-lg"
                    >
                      <ListboxOptions
                        static
                        className="shadow-xs max-h-60 overflow-auto rounded-md py-1 text-base leading-6 focus:outline-none sm:text-sm sm:leading-5"
                      >
                        {filteredUserData?.map((user) => (
                          <ListboxOption key={user.id} value={user}>
                            {({ selected, active }) => (
                              <div
                                className={`${
                                  active
                                    ? 'bg-indigo-600 text-white'
                                    : 'text-gray-300'
                                } relative cursor-default select-none py-2 pl-8 pr-4`}
                              >
                                <span
                                  className={`${
                                    selected ? 'font-semibold' : 'font-normal'
                                  } flex items-center`}
                                >
                                  <CachedImage
                                    type="avatar"
                                    src={user.avatar}
                                    alt=""
                                    className="h-6 w-6 flex-shrink-0 rounded-full object-cover"
                                    width={24}
                                    height={24}
                                  />
                                  <span className="ml-3 block flex-shrink-0">
                                    {user.displayName}
                                  </span>
                                  {user.displayName.toLowerCase() !==
                                    user.email && (
                                    <span className="ml-1 truncate text-gray-400">
                                      ({user.email})
                                    </span>
                                  )}
                                </span>
                                {selected && (
                                  <span
                                    className={`${
                                      active ? 'text-white' : 'text-indigo-600'
                                    } absolute inset-y-0 left-0 flex items-center pl-1.5`}
                                  >
                                    <CheckIcon className="h-5 w-5" />
                                  </span>
                                )}
                              </div>
                            )}
                          </ListboxOption>
                        ))}
                      </ListboxOptions>
                    </Transition>
                  </div>
                </>
              )}
            </Listbox>
          )}
        {isAnime && (
          <div className="mt-4 italic">
            {intl.formatMessage(messages.animenote)}
          </div>
        )}
      </div>
    </>
  );
};

export default AdvancedRequester;
