export type Episode = {
  id: number;
  seasonNumber: number;
  episodeNumber: number;
  title: string;
  hasFile: boolean;
  monitored: boolean;
  /** Sonarr's air date, absent for an episode without one. */
  airDateUtc?: string;
  queueStatus?: 'downloading' | 'queued' | 'importing' | 'manual-import';
  /** Sonarr 5: when the episode was last grabbed. */
  grabDate?: string;
  /** Monitored, no file, grabbed over 6 hours ago and no longer queued. */
  grabStalled?: boolean;
  /** The embedded tracks of the episode's file, when Sonarr read them. */
  tracks?: EpisodeTracks;
};

/** Lowercased ISO 639-2 codes (`jpn`, `eng`; `und` for none named). */
export type EpisodeTracks = {
  audioLanguages: string[];
  subtitleLanguages: string[];
};

export type ServarrSeason = {
  seasonNumber: number;
  episodes: Episode[];
  /** Sonarr 5: the quality names of the season's files. */
  fileQualities?: string[];
  /** Sonarr 5: `singleEpisode`, `multiEpisode`, `seasonPack`, ... */
  releaseTypes?: string[];
};

export type ServarrContext = {
  mediaType: 'movie' | 'tv';
  service: { type: string; name: string };
  seasons?: ServarrSeason[];
  nativeUrl?: string;
  /** The series' episode order, where Sonarr reports one (Sonarr 5). */
  seasonOrder?: { type: string; name?: string };
};

export type ImportSource = { token: string; kind: 'queue'; label: string };
/**
 * An import warning: `reason` is the Arr's text; `code` is Sonarr 5's
 * typed reason (e.g. `executableFile`).
 */
export type Rejection = { reason: string; type?: string; code?: string };
/** A Sonarr 5 release rejection with its typed reason (e.g. `blocklisted`). */
export type ReleaseRejection = {
  message: string;
  code?: string;
  type?: string;
};

export type Release = {
  token: string;
  title: string;
  quality?: string;
  size: number;
  ageHours: number;
  indexer: string;
  protocol: string;
  seeders?: number;
  rejections: string[];
  /** Sonarr 5: the rejections with their typed reasons. */
  rejectionDetails?: ReleaseRejection[];
  rejected: boolean;
  downloadAllowed: boolean;
  /** Sonarr 5: when the release was grabbed before, and when that failed. */
  history?: { grabbed?: string; failed?: string };
  /**
   * Sonarr 5: a pack of several seasons. Sonarr never grabs one on its own,
   * but imports every season of one grabbed from here.
   */
  multiSeason?: boolean;
  seasonNumbers?: number[];
  /** The TMDB id the indexer announced, when it isn't this title's. */
  otherTmdbId?: number;
};

export type ImportCandidate = {
  token: string;
  source?: string;
  /** The Arr may leave it out. */
  name: string | null;
  relativePath?: string;
  folderName?: string;
  size: number;
  quality?: string;
  languages: string[];
  releaseGroup?: string;
  customFormats: string[];
  customFormatScore?: number;
  rejections: Rejection[];
  seasonNumber?: number;
  episodes?: Episode[];
  complete: boolean;
  /**
   * What the Arr left out that an import needs: `series`, `seasonNumber`,
   * `episodes` (picked episodes stand in for them), `movie`, `quality`,
   * `languages` (both can be chosen).
   */
  missing?: string[];
  /** The Arr's ids of the detected quality and languages; 0 is Unknown. */
  qualityId?: number;
  languageIds?: number[];
  /**
   * Not a video file, or flagged as potentially dangerous, executable or of
   * a type rejected in the Arr: never importable.
   */
  unsafe?:
    | 'dangerousFile'
    | 'executableFile'
    | 'userRejectedExtension'
    | 'unsupportedExtension';
  /**
   * From a multi-season download whose season Sonarr couldn't tell for this
   * file: import only to episodes picked for it.
   */
  multiSeason?: boolean;
};

export const formatSize = (size: number) =>
  `${(size / 1024 / 1024 / 1024).toFixed(2)} GB`;

export type ImportOption = { id: number; name: string };
export type ImportOptions = {
  qualities: ImportOption[];
  languages: ImportOption[];
};
