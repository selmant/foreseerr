//! The Silo scanners: `silo-full-scan` and `silo-recently-added-scan`.
//!
//! Both read Silo's administrator catalog listing
//! (`GET /api/v2/admin/catalog/items`), which pages every movie, series
//! and episode of the enabled libraries with their provider ids and files,
//! with Foreseerr's API key. The availability rules are the Jellyfin
//! scan's: a movie or episode is available in 4K when it has a 4K file and
//! a 4K Radarr or Sonarr server exists, in standard quality when it has
//! another file (or any file, without a 4K server); a season's count is the
//! episodes found against what TMDB lists.
//!
//! The full scan reads the episodes of every enabled library once and
//! keeps that index; the recently-added scan reads what Silo first saw
//! since the last scan (`added_after`), adds the new episodes to the index
//! and processes the titles they belong to. Silo's `added_at` doesn't move
//! when a title gains a file, so a new 4K copy of a title Silo already had
//! waits for the full scan.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use anyhow::{anyhow, Result};
use serde_json::Value;

use super::scanbase::{js_truthy, parse_date, Kind, Scan, BUNDLE_SIZE};
use super::scanmedia::{MovieOpts, ProcessableSeason, ShowOpts};
use super::scantmdb::{resolve_imdb, seasons_of, tv_show};
use super::JobCtx;
use crate::silo::{CatalogFilter, CatalogItem, Silo, SiloError};

/// `silo-full-scan`.
pub static FULL: Kind = Kind::library("silo-full-scan", "Silo Sync");
/// `silo-recently-added-scan`.
pub static RECENT: Kind = Kind::library("silo-recently-added-scan", "Silo Sync");

/// How far before the last scan's start the recently-added scan looks, for
/// items Silo was still matching then.
const OVERLAP_MS: i64 = 15 * 60 * 1000;
/// How far back the first recently-added scan after a start looks.
const FIRST_LOOKBACK_MS: i64 = 24 * 60 * 60 * 1000;
/// The most ids one `content_ids` read takes.
const IDS_PER_READ: usize = 200;

/// When the last scan (either kind) started, in milliseconds.
static LAST_START: Mutex<Option<i64>> = Mutex::new(None);
/// The episode index the last scan built, for the recently-added scan.
static EPISODES: LazyLock<Mutex<Option<EpisodeIndex>>> = LazyLock::new(|| Mutex::new(None));

/// `silo-full-scan`.
///
/// # Errors
///
/// None: a failed scan is logged.
pub async fn run_full(job: &JobCtx) -> Result<()> {
    Box::pin(run(job, &FULL, false)).await;
    Ok(())
}

/// `silo-recently-added-scan`.
///
/// # Errors
///
/// None: a failed scan is logged.
pub async fn run_recent(job: &JobCtx) -> Result<()> {
    Box::pin(run(job, &RECENT, true)).await;
    Ok(())
}

async fn run(job: &JobCtx, kind: &'static Kind, recent: bool) {
    if job
        .settings
        .get("/main/mediaServerType")
        .and_then(Value::as_i64)
        != Some(crate::silo::SERVER_TYPE)
    {
        return;
    }
    let scan = Scan::start(job, kind);
    let started = crate::clock::now_millis();
    match Box::pin(scan_libraries(&scan, recent)).await {
        Ok(()) => *crate::sync::lock(&LAST_START) = Some(started),
        Err(e) => scan.error("Sync interrupted", &e),
    }
    scan.end();
}

/// What a file offers: standard quality, 4K, or neither when the episode's
/// file is listed under an earlier episode it shares a file with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Files {
    /// A file below 4K.
    pub standard: bool,
    /// A 4K file.
    pub uhd: bool,
}

impl Files {
    /// The files of an item that are in `libraries` (every file without a
    /// list).
    #[must_use]
    pub fn of(item: &CatalogItem, libraries: Option<&HashSet<String>>) -> Self {
        let mut files = Self::default();
        for version in &item.versions {
            if libraries.is_some_and(|l| !l.contains(&version.library_id)) {
                continue;
            }
            if version.is4k() {
                files.uhd = true;
            } else {
                files.standard = true;
            }
        }
        files
    }

    const fn any(self) -> bool {
        self.standard || self.uhd
    }
}

/// One episode as the scans count it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    /// Its content id.
    pub content_id: String,
    /// Its season.
    pub season: i64,
    /// Its number in the season.
    pub number: i64,
    /// Its files.
    pub files: Files,
}

/// The episodes of each series, by the series' content id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EpisodeIndex(HashMap<String, Vec<Episode>>);

impl EpisodeIndex {
    /// Add an episode listing item (replacing what was known of it). Items
    /// that aren't episodes, or have no series, season or number, are
    /// left out; so are episodes with no file in `libraries`, unless they
    /// share an earlier episode's file.
    pub fn add(&mut self, item: &CatalogItem, libraries: Option<&HashSet<String>>) {
        let (Some(series), Some(season), Some(number)) =
            (&item.series_id, item.season_number, item.episode_number)
        else {
            return;
        };
        if item.kind != "episode" {
            return;
        }
        let files = Files::of(item, libraries);
        if !files.any() && !item.versions.is_empty() {
            // Every file is in a library Foreseerr doesn't scan.
            return;
        }
        let list = self.0.entry(series.clone()).or_default();
        list.retain(|e| e.content_id != item.content_id);
        list.push(Episode {
            content_id: item.content_id.clone(),
            season,
            number,
            files,
        });
    }

    /// A series' episodes, sorted, with episodes that share an earlier
    /// episode's file taking that file's quality.
    #[must_use]
    pub fn series(&self, series_id: &str) -> Vec<Episode> {
        let mut list = self.0.get(series_id).cloned().unwrap_or_default();
        list.sort_by_key(|e| (e.season, e.number));
        let mut carried: Option<(i64, Files)> = None;
        for episode in &mut list {
            if episode.files.any() {
                carried = Some((episode.season, episode.files));
            } else if let Some((season, files)) = carried.filter(|(s, _)| *s == episode.season) {
                episode.files = files;
                carried = Some((season, files));
            }
        }
        // A shared file whose first episode is in another library.
        list.retain(|e| e.files.any());
        list
    }

    /// Whether the index knows the series.
    #[must_use]
    pub fn has(&self, series_id: &str) -> bool {
        self.0.contains_key(series_id)
    }
}

/// The standard and 4K episodes of one season, as the Jellyfin scan counts
/// them: without a 4K Sonarr server every episode is standard.
#[must_use]
pub fn count_season(episodes: &[Episode], season: i64, enable4k: bool) -> (i64, i64) {
    let mut standard = 0;
    let mut uhd = 0;
    for episode in episodes.iter().filter(|e| e.season == season) {
        if !enable4k {
            standard += 1;
            continue;
        }
        if episode.files.standard {
            standard += 1;
        }
        if episode.files.uhd {
            uhd += 1;
        }
    }
    (standard, uhd)
}

/// The libraries Foreseerr scans: `settings.silo.libraries` with `enabled`.
fn enabled_libraries(job: &JobCtx) -> Vec<Value> {
    job.settings
        .get("/silo/libraries")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter(|l| js_truthy(l.get("enabled")))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn library_id(library: &Value) -> String {
    crate::media::js_string(library.get("id")).into_owned()
}

/// One run's scanner with its client.
struct SiloScan<'s> {
    scan: &'s Scan<'s>,
    silo: Silo,
    libraries: HashSet<String>,
    episodes: EpisodeIndex,
    /// Titles this run already processed (a title in two libraries).
    done: Mutex<HashSet<String>>,
}

/// Read a catalog listing into a list, reporting Silo's refusals as
/// errors.
async fn listing(silo: &Silo, filter: &CatalogFilter) -> Result<Vec<CatalogItem>> {
    silo.catalog(filter)
        .await
        .map_err(|e: SiloError| anyhow!("{e}"))
}

/// Every episode of the given libraries (all libraries without a list).
async fn episode_index(silo: &Silo, libraries: Option<&HashSet<String>>) -> Result<EpisodeIndex> {
    let mut index = EpisodeIndex::default();
    let filter = CatalogFilter {
        kind: Some("episode"),
        ..CatalogFilter::default()
    };
    silo.catalog_pages(&filter, |items| {
        for item in &items {
            index.add(item, libraries);
        }
        Ok(())
    })
    .await
    .map_err(|e| anyhow!("{e}"))?;
    Ok(index)
}

async fn scan_libraries(scan: &Scan<'_>, recent: bool) -> Result<()> {
    let job = scan.job;
    let libraries = enabled_libraries(job);
    scan.set_list(&libraries);
    let silo = Silo::from_settings(job.state.outbound.clone(), &job.settings);
    let ids: HashSet<String> = libraries.iter().map(library_id).collect();
    let since = crate::sync::lock(&LAST_START).map_or_else(
        || crate::clock::now_millis() - FIRST_LOOKBACK_MS,
        |last| last - OVERLAP_MS,
    );
    let cached = if recent {
        crate::sync::lock(&EPISODES).clone()
    } else {
        None
    };
    let episodes = if let Some(index) = cached {
        index
    } else {
        scan.info("Reading the episodes of the Silo libraries");
        episode_index(&silo, Some(&ids)).await?
    };
    let mut run = SiloScan {
        scan,
        silo,
        libraries: ids,
        episodes,
        done: Mutex::new(HashSet::new()),
    };
    for library in &libraries {
        scan.set_current(library);
        let name = crate::media::js_string(library.get("name"));
        let id = library_id(library);
        let items = if recent {
            scan.info(&format!(
                "Beginning to process recently added for library: {name}"
            ));
            run.recently_added(&id, since).await?
        } else {
            scan.info(&format!("Beginning to process library: {name}"));
            run.titles(&id).await?
        };
        scan.set_total(i64::try_from(items.len()).unwrap_or(i64::MAX));
        let this = &run;
        scan.bundles(&items, BUNDLE_SIZE, |item| this.process(item))
            .await?;
    }
    *crate::sync::lock(&EPISODES) = Some(run.episodes);
    scan.info(if recent {
        "Recently Added Scan Complete"
    } else {
        "Full Scan Complete"
    });
    Ok(())
}

impl SiloScan<'_> {
    /// The movies and series of a library.
    async fn titles(&self, library: &str) -> Result<Vec<CatalogItem>> {
        let mut out = Vec::new();
        for kind in ["movie", "series"] {
            let filter = CatalogFilter {
                library_id: Some(library.to_owned()),
                kind: Some(kind),
                ..CatalogFilter::default()
            };
            out.extend(listing(&self.silo, &filter).await?);
        }
        Ok(out)
    }

    /// The movies and series of a library Silo first saw since `since`,
    /// and the series new episodes belong to; the new episodes join the
    /// index.
    async fn recently_added(&mut self, library: &str, since: i64) -> Result<Vec<CatalogItem>> {
        let filter = CatalogFilter {
            library_id: Some(library.to_owned()),
            added_after: Some(crate::clock::Utc::from_unix_millis(since).iso_string()),
            ..CatalogFilter::default()
        };
        let added = listing(&self.silo, &filter).await?;
        let mut titles: Vec<CatalogItem> = Vec::new();
        let mut series: Vec<String> = Vec::new();
        for item in added {
            match item.kind.as_str() {
                "episode" => {
                    self.episodes.add(&item, Some(&self.libraries));
                    if let Some(id) = &item.series_id {
                        if !series.contains(id) {
                            series.push(id.clone());
                        }
                    }
                }
                "movie" | "series" => titles.push(item),
                _ => {}
            }
        }
        series.retain(|id| !titles.iter().any(|t| t.content_id == *id));
        // A series whose episodes the index doesn't hold yet (it was added
        // to the library after the index was read): read them all.
        if series.iter().any(|id| !self.episodes.has(id)) {
            self.episodes = episode_index(&self.silo, Some(&self.libraries)).await?;
        }
        for chunk in series.chunks(IDS_PER_READ) {
            let filter = CatalogFilter {
                content_ids: chunk.to_vec(),
                ..CatalogFilter::default()
            };
            titles.extend(listing(&self.silo, &filter).await?);
        }
        Ok(titles)
    }

    async fn process(&self, item: CatalogItem) {
        if !crate::sync::lock(&self.done).insert(item.content_id.clone()) {
            return;
        }
        let result = match item.kind.as_str() {
            "movie" => self.process_movie(&item).await,
            "series" => self.process_show(&item).await,
            _ => Ok(()),
        };
        if let Err(e) = result {
            tracing::error!(
                label = self.scan.kind.label,
                errorMessage = %format!("{e:#}"),
                "Failed to process Silo item, id: {}",
                item.content_id
            );
        }
    }

    async fn process_movie(&self, item: &CatalogItem) -> Result<()> {
        let job = self.scan.job;
        let files = Files::of(item, Some(&self.libraries));
        if !files.any() {
            return Ok(());
        }
        let tmdb_id = match (item.tmdb(), item.imdb()) {
            (Some(id), _) => id,
            (None, Some(imdb)) => resolve_imdb(job, imdb).await?,
            (None, None) => {
                tracing::debug!(
                    label = self.scan.kind.label,
                    siloItemId = %item.content_id,
                    "No TMDB or IMDb id for this title (not matched in Silo yet?). Skipping"
                );
                return Ok(());
            }
        };
        let enable4k = self.scan.enable4k_movie;
        let base = MovieOpts {
            media_added_at: item.added_at.as_deref().and_then(parse_date),
            jellyfin_media_id: Some(item.content_id.clone()),
            imdb_id: item.imdb().map(str::to_owned),
            ..MovieOpts::new(&item.title)
        };
        if files.standard || (!enable4k && files.uhd) {
            self.scan.process_movie(tmdb_id, &base).await?;
        }
        if files.uhd && enable4k {
            let o = MovieOpts { is4k: true, ..base };
            self.scan.process_movie(tmdb_id, &o).await?;
        }
        Ok(())
    }

    async fn process_show(&self, item: &CatalogItem) -> Result<()> {
        let job = self.scan.job;
        let mut show = None;
        if let Some(tmdb) = item.tmdb() {
            match tv_show(job, Some(tmdb), None).await {
                Ok(found) => show = Some(found),
                Err(_) => self.debug_item("Unable to find TMDb ID for this title.", item),
            }
        }
        if show.is_none() {
            if let Some(tvdb) = item.tvdb() {
                match tv_show(job, None, Some(tvdb)).await {
                    Ok(found) => show = Some(found),
                    Err(_) => self.debug_item("Unable to find TVDb ID for this title.", item),
                }
            }
        }
        let Some(show) = show else {
            self.debug_item(
                &format!("No information found for the show: {}", item.title),
                item,
            );
            return Ok(());
        };
        let settings = job.current_settings().await?;
        let specials = js_truthy(settings.get("/main/enableSpecialEpisodes"));
        let episodes = self.episodes.series(&item.content_id);
        let enable4k = self.scan.enable4k_show;
        let seasons: Vec<ProcessableSeason> = seasons_of(&show, specials)
            .into_iter()
            .map(|(number, total)| {
                let (standard, uhd) = count_season(&episodes, number, enable4k);
                ProcessableSeason {
                    season_number: number,
                    total_episodes: total,
                    episodes: standard,
                    episodes4k: uhd,
                    ..ProcessableSeason::default()
                }
            })
            .collect();
        let o = ShowOpts {
            media_added_at: item.added_at.as_deref().and_then(parse_date),
            jellyfin_media_id: Some(item.content_id.clone()),
            title: crate::media::js_string(show.get("name")).into_owned(),
            ..ShowOpts::default()
        };
        let show_id = show
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("TMDB answered without an id"))?;
        let tvdb_id = show
            .get("external_ids")
            .and_then(|e| e.get("tvdb_id"))
            .and_then(Value::as_i64);
        self.scan.process_show(show_id, tvdb_id, &seasons, &o).await
    }

    fn debug_item(&self, message: &str, item: &CatalogItem) {
        tracing::debug!(label = self.scan.kind.label, siloItemId = %item.content_id, "{message}");
    }
}

/// What the availability sync needs of the whole catalog: each title's
/// files and each series' episodes, in every library.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    titles: HashMap<String, Files>,
    series: HashSet<String>,
    episodes: EpisodeIndex,
}

impl Catalog {
    /// Read the whole catalog listing.
    ///
    /// # Errors
    ///
    /// When Silo can't be read.
    pub async fn load(silo: &Silo) -> Result<Self, SiloError> {
        let mut catalog = Self::default();
        silo.catalog_pages(&CatalogFilter::default(), |items| {
            for item in &items {
                match item.kind.as_str() {
                    "movie" => {
                        catalog
                            .titles
                            .insert(item.content_id.clone(), Files::of(item, None));
                    }
                    "series" => {
                        catalog.series.insert(item.content_id.clone());
                    }
                    "episode" => catalog.episodes.add(item, None),
                    _ => {}
                }
            }
            Ok(())
        })
        .await?;
        Ok(catalog)
    }

    /// Whether a movie or series is in Silo with a file of the quality (a
    /// series with an episode of it). Without a 4K server of the kind,
    /// any file counts as standard.
    #[must_use]
    pub fn has(&self, content_id: &str, four_k: bool, enable4k: bool) -> bool {
        let wanted = |files: Files| {
            if four_k {
                files.uhd
            } else if enable4k {
                files.standard
            } else {
                files.any()
            }
        };
        if self.series.contains(content_id) {
            return self
                .episodes
                .series(content_id)
                .iter()
                .any(|e| wanted(e.files));
        }
        self.titles.get(content_id).copied().is_some_and(wanted)
    }

    /// Whether a series has an episode of the quality in a season.
    #[must_use]
    pub fn season_has(&self, series_id: &str, season: i64, four_k: bool, enable4k: bool) -> bool {
        let (standard, uhd) = count_season(&self.episodes.series(series_id), season, enable4k);
        if four_k {
            uhd > 0
        } else {
            standard > 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<CatalogItem> {
        #[derive(serde::Deserialize)]
        struct Page {
            items: Vec<CatalogItem>,
        }
        serde_json::from_str::<Page>(&crate::silo::tests::fixture("admin_catalog_items"))
            .map(|p| p.items)
            .unwrap_or_default()
    }

    #[test]
    fn counts_seasons_with_shared_files() {
        let mut index = EpisodeIndex::default();
        for item in items() {
            index.add(&item, None);
        }
        let breaking_bad = index.series("series-tvdb-81189");
        assert_eq!(
            breaking_bad
                .iter()
                .map(|e| (e.season, e.number))
                .collect::<Vec<_>>(),
            vec![(1, 1), (1, 2), (1, 3), (1, 4), (2, 1)],
            "every episode, the one sharing S01E03's file included"
        );
        assert_eq!(count_season(&breaking_bad, 1, true), (4, 0), "season 1");
        assert_eq!(count_season(&breaking_bad, 2, true), (1, 0), "season 2");
        assert_eq!(count_season(&breaking_bad, 3, true), (0, 0), "no season 3");
        let severance = index.series("series-tvdb-371980");
        assert_eq!(
            count_season(&severance, 1, true),
            (1, 1),
            "one 1080p and one 2160p episode"
        );
        assert_eq!(
            count_season(&severance, 1, false),
            (2, 0),
            "without a 4K Sonarr every episode is standard"
        );
    }

    #[test]
    fn libraries_narrow_the_files() {
        let mut index = EpisodeIndex::default();
        let elsewhere: HashSet<String> = std::iter::once(String::from("9")).collect();
        for item in items() {
            index.add(&item, Some(&elsewhere));
        }
        assert!(
            index.series("series-tvdb-81189").is_empty(),
            "no episode has a file in library 9"
        );
        let inception = items()
            .into_iter()
            .find(|i| i.content_id == "movie-tmdb-27205");
        assert_eq!(
            inception.map(|i| Files::of(&i, None)),
            Some(Files {
                standard: true,
                uhd: true
            }),
            "two versions"
        );
    }

    #[test]
    fn catalog_lookups() {
        let mut catalog = Catalog::default();
        for item in items() {
            match item.kind.as_str() {
                "movie" => {
                    catalog
                        .titles
                        .insert(item.content_id.clone(), Files::of(&item, None));
                }
                "series" => {
                    catalog.series.insert(item.content_id.clone());
                }
                _ => catalog.episodes.add(&item, None),
            }
        }
        assert!(
            catalog.has("movie-tmdb-603", false, true),
            "The Matrix in 1080p"
        );
        assert!(!catalog.has("movie-tmdb-603", true, true), "but not in 4K");
        assert!(
            catalog.has("local-6f719db26f77b4b984b30fa66b38", false, false),
            "a 4K-only movie counts as standard without a 4K Radarr"
        );
        assert!(
            !catalog.has("local-6f719db26f77b4b984b30fa66b38", false, true),
            "and not with one"
        );
        assert!(
            catalog.has("series-tvdb-371980", true, true),
            "a 4K episode"
        );
        assert!(
            catalog.season_has("series-tvdb-81189", 2, false, true),
            "season 2"
        );
        assert!(
            !catalog.season_has("series-tvdb-81189", 3, false, true),
            "no season 3"
        );
        assert!(!catalog.has("movie-tmdb-1", false, false), "gone");
    }
}
