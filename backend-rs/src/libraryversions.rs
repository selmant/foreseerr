//! Which versions of a media server's item belong to a named server.
//!
//! A library can show every copy of a title as one item with several
//! versions. A version whose label is the version name of a Radarr or
//! Sonarr entry (see `crate::serviceslot`) is that server's copy, which has
//! a status of its own: it must not make the copy `media` describes
//! available.
//!
//! Jellyfin labels the versions of an item in their `Name`, but only while
//! there are several: a lone `Title (Year) - Label.mkv` is named after its
//! whole file. So the label is read from the file name first, by the rules
//! Jellyfin documents for naming versions.
//!
//! It also says in which order a user is offered the versions of an item
//! ([`PlayOrder`]). Every version is an item of its own to Jellyfin, with
//! the id of its media source: opened or played by that id, it comes first.

use anyhow::{Context as _, Result};
use serde_json::Value;

use crate::db::{Bind, Db};
use crate::jellyfin::Item;
use crate::librarymap::resumable;
use crate::serviceslot::{button_label, opted_in, reads_as, servers_in};
use crate::settings::Settings;

/// What Jellyfin takes between a movie's folder name and the label.
const DELIMITERS: [char; 3] = ['-', '_', '.'];

/// A version name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VersionName {
    /// As the server has it.
    shown: String,
    /// As [`reads_as`] spells it.
    reads: String,
}

/// The version names of one kind of server.
#[derive(Debug, Clone, Default)]
pub struct NamedVersions(Vec<VersionName>);

/// The name of the file at `path`, without its extension, and of its
/// folder. The path is the media server's: either separator can occur.
fn file_and_folder(path: &str) -> (&str, &str) {
    let mut parts = path.rsplit(['/', '\\']);
    let file = parts.next().unwrap_or_default();
    let folder = parts.next().unwrap_or_default();
    (file.rsplit_once('.').map_or(file, |(stem, _)| stem), folder)
}

/// Whether a file name in lower case ends with an episode number: `s01e01`,
/// `1x01`, or the end of `s01e01-e02` and `s01e01-02`.
fn ends_with_episode_number(file: &str) -> bool {
    let digits = |c: char| c.is_ascii_digit();
    let before = file.trim_end_matches(digits);
    before.len() < file.len()
        && (before
            .strip_suffix(['e', 'x'])
            .is_some_and(|rest| rest.ends_with(|c| digits(c) || c == '-'))
            || before
                .strip_suffix('-')
                .is_some_and(ends_with_episode_number))
}

/// The label of a movie file: what follows the name of its folder, `None`
/// when the file is not named after the folder or has no label.
fn movie_label(path: &str) -> Option<String> {
    let (file, folder) = file_and_folder(path);
    let file = reads_as(file);
    let rest = file
        .strip_prefix(&reads_as(folder))
        .filter(|_| !folder.is_empty())?
        .trim_start();
    let label = rest.strip_prefix(DELIMITERS)?.trim_start();
    (!label.is_empty()).then(|| label.to_owned())
}

impl NamedVersions {
    /// Those of `settings[section]` (`/radarr` or `/sonarr`).
    #[must_use]
    pub fn of(settings: &Settings, section: &str) -> Self {
        Self(
            servers_in(settings.data(), section)
                .iter()
                .filter(|server| opted_in(server))
                .filter_map(button_label)
                .map(|label| VersionName {
                    shown: label.to_owned(),
                    reads: reads_as(label),
                })
                .collect(),
        )
    }

    /// Whether there is no named server: every version counts, and nobody
    /// has to ask for them.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn named(&self, label: &str) -> Option<&VersionName> {
        self.0.iter().find(|name| name.reads == label)
    }

    /// The version name the file of an episode is labelled with. `file` is its name as [`reads_as`] spells it: `Show - S01E01 - Label`
    /// or `Show - S01E01 - Title - Label`, where only the end can be told to
    /// be a label, or `Show - S01E01_Label` with any of the delimiters.
    fn of_episode(&self, file: &str) -> Option<&VersionName> {
        self.0
            .iter()
            .filter(|name| {
                file.strip_suffix(name.reads.as_str()).is_some_and(|rest| {
                    rest.ends_with(" - ")
                        || rest
                            .strip_suffix(DELIMITERS)
                            .is_some_and(ends_with_episode_number)
                })
            })
            // One name can end like another: "Kids" and "Dub - Kids".
            .max_by_key(|name| name.reads.len())
    }

    /// Whether a media source of a movie, or of an episode, is a named
    /// server's.
    fn owns(&self, source: &Value, episode: bool) -> bool {
        self.name_of(source, episode).is_some()
    }

    /// The version name of the server a media source of a movie, or of an
    /// episode, belongs to.
    fn name_of(&self, source: &Value, episode: bool) -> Option<&VersionName> {
        let text = |key: &str| source.get(key).and_then(Value::as_str).unwrap_or_default();
        let path = text("Path");
        let name = reads_as(text("Name"));
        if path.is_empty() {
            return self.named(&name);
        }
        // Where there is a file, `Name` alone isn't enough. It can be a part
        // of the label: of "EN-Dub" and "EN-Sub" Jellyfin leaves out what
        // they share. And a file without a label is named after itself,
        // which a title can have in common with a version.
        let file = reads_as(file_and_folder(path).0);
        if episode {
            return self.of_episode(&file);
        }
        movie_label(path).map_or_else(
            // Grouped by hand from another folder.
            || {
                self.named(&name)
                    .filter(|_| file.ends_with(&format!(" - {name}")))
            },
            |label| self.named(&label),
        )
    }

    /// The versions of an item with these `MediaSources`: the named
    /// servers', and the others.
    #[must_use]
    pub fn split<'s>(
        &self,
        item_type: Option<&str>,
        sources: Option<&'s Value>,
    ) -> (Vec<&'s Value>, Vec<&'s Value>) {
        let episode = item_type == Some("Episode");
        sources
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .partition(|source| self.owns(source, episode))
    }

    /// The item without the versions of named servers; `None` when it has
    /// no other.
    #[must_use]
    pub fn without_named(&self, mut item: Value) -> Option<Value> {
        let kind = item.get("Type").and_then(Value::as_str);
        // Without versions in the answer nothing says they are named.
        let (named, others) = self.split(kind, item.get("MediaSources"));
        if others.is_empty() && !named.is_empty() {
            return None;
        }
        let episode = kind == Some("Episode");
        if let Some(Value::Array(sources)) = item.get_mut("MediaSources") {
            sources.retain(|source| !self.owns(source, episode));
        }
        Some(item)
    }
}

/// The version a user wants Play to start: `user_settings.playVersion`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PlayFirst {
    /// The one the library puts first.
    #[default]
    Library,
    /// The first that belongs to no named server.
    Standard,
    /// The one with this version name, as [`reads_as`] spells it.
    Named(String),
}

/// How `playVersion` stores [`PlayFirst::Standard`]. No server can have it
/// as its version name.
const STANDARD: &str = "standard";

impl PlayFirst {
    /// From the stored `playVersion`.
    #[must_use]
    pub fn stored(value: Option<&str>) -> Self {
        match value.map(reads_as) {
            None => Self::Library,
            Some(name) if name.is_empty() => Self::Library,
            Some(name) if name == STANDARD => Self::Standard,
            Some(name) => Self::Named(name),
        }
    }
}

/// The `playVersion` to store for `sent`: [`STANDARD`] or the version name
/// of a server, spelled as the server has it. `None` when it is neither.
#[must_use]
pub fn play_version(settings: &Settings, sent: &str) -> Option<String> {
    let sent = reads_as(sent);
    if sent == STANDARD {
        return Some(sent);
    }
    ["/radarr", "/sonarr"].iter().find_map(|section| {
        let names = NamedVersions::of(settings, section);
        names.named(&sent).map(|name| name.shown.clone())
    })
}

/// Let the users who play the version `old` first keep doing so when it is
/// renamed to `new`.
///
/// # Errors
///
/// Fails on database errors.
pub async fn rename_play_version(db: &Db, old: &str, new: Option<&str>) -> Result<()> {
    let chosen = db
        .rows(
            r#"SELECT DISTINCT "playVersion" AS "name" FROM "user_settings" WHERE "playVersion" IS NOT NULL"#,
            &[],
        )
        .await
        .context("reading the versions played first")?;
    for name in chosen
        .iter()
        .filter_map(|row| row.get("name").and_then(Value::as_str))
        .filter(|name| reads_as(name) == reads_as(old))
    {
        db.execute(
            r#"UPDATE "user_settings" SET "playVersion" = ?1 WHERE "playVersion" = ?2"#,
            &[
                Bind::OptText(new.map(str::to_owned)),
                Bind::Text(name.to_owned()),
            ],
        )
        .await
        .context("saving the versions played first")?;
    }
    Ok(())
}

/// One version of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Its item id, which is the id of its media source.
    pub id: String,
    /// What to call it; `None` for the one file without a label beside the
    /// named servers', which is the standard version.
    pub name: Option<String>,
}

/// The order in which a user is offered the versions of an item.
#[derive(Debug, Clone, Default)]
pub struct PlayOrder {
    movies: NamedVersions,
    shows: NamedVersions,
    first: PlayFirst,
}

impl PlayOrder {
    /// For a user with this stored `playVersion`.
    #[must_use]
    pub fn new(settings: &Settings, stored: Option<&str>) -> Self {
        Self {
            movies: NamedVersions::of(settings, "/radarr"),
            shows: NamedVersions::of(settings, "/sonarr"),
            first: PlayFirst::stored(stored),
        }
    }

    /// A playable named-only episode does not cover a standard request.
    pub(crate) fn named_only_episode(&self, item: &Item) -> bool {
        let (named, others) = self.shows.split(Some("Episode"), item.raw("MediaSources"));
        !named.is_empty() && others.is_empty()
    }

    /// The versions of a movie or an episode listed with its
    /// `MediaSources`, the one Play starts first; `None` when it has one or
    /// they weren't asked for.
    ///
    /// The library's order stays when it lacks the wanted version, and while
    /// one is half watched: Jellyfin lists that one first, so that it
    /// resumes. The item itself only tells when it is the half-watched
    /// version; otherwise another version than itself comes first.
    #[must_use]
    pub fn versions(&self, item: &Item) -> Option<Vec<Version>> {
        let episode = item.is("Episode");
        let names = if episode { &self.shows } else { &self.movies };
        let sources: Vec<(&str, &Value, Option<&VersionName>)> = item
            .raw("MediaSources")?
            .as_array()?
            .iter()
            .filter_map(|source| {
                let id = source.get("Id").and_then(Value::as_str)?;
                (!id.is_empty()).then(|| (id, source, names.name_of(source, episode)))
            })
            .collect();
        let (first, _, _) = sources.first().filter(|_| sources.len() > 1)?;
        let wanted = if resumable(item) || *first != item.id() {
            None
        } else {
            match &self.first {
                PlayFirst::Library => None,
                PlayFirst::Standard => sources.iter().position(|(_, _, name)| name.is_none()),
                PlayFirst::Named(wanted) => sources
                    .iter()
                    .position(|(_, _, name)| name.is_some_and(|n| n.reads == *wanted)),
            }
        };
        let unlabelled = |source: &Value| {
            let text = |key: &str| source.get(key).and_then(Value::as_str).unwrap_or_default();
            text("Name").is_empty() || text("Name") == file_and_folder(text("Path")).0
        };
        let count = |matches: &dyn Fn(&Value, Option<&VersionName>) -> bool| {
            sources.iter().filter(|(_, s, n)| matches(s, *n)).count()
        };
        // What tells the standard version apart is that it has no label.
        let one_unlabelled = !names.is_empty() && count(&|s, n| n.is_none() && unlabelled(s)) == 1;
        let mut versions: Vec<Version> = sources
            .iter()
            .map(|(id, source, name)| {
                let own = source
                    .get("Name")
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty());
                let name = match name {
                    // Two files of one server: the library tells them apart.
                    Some(name) if count(&|_, n| n == Some(name)) == 1 => Some(name.shown.as_str()),
                    None if one_unlabelled && unlabelled(source) => None,
                    Some(_) | None => own,
                };
                Version {
                    id: (*id).to_owned(),
                    name: name.map(str::to_owned),
                }
            })
            .collect();
        if let Some(wanted) = wanted.and_then(|index| versions.get_mut(..=index)) {
            wanted.rotate_right(1);
        }
        Some(versions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(labels: &[&str]) -> Result<NamedVersions> {
        let mut servers = vec![json!({"id": 0, "isDefault": true, "buttonLabel": "Main"})];
        servers.extend(labels.iter().map(|l| json!({"id": 1, "buttonLabel": l})));
        let settings = Settings::from_file_value(json!({ "radarr": servers }), None)?;
        assert!(NamedVersions::of(&settings, "/sonarr").is_empty(), "kinds");
        Ok(NamedVersions::of(&settings, "/radarr"))
    }

    /// Names and paths as Jellyfin 12.4 answers them.
    #[test]
    fn movie_versions() -> Result<()> {
        assert_eq!(movie_label("Film/Film - .NET.mkv").as_deref(), Some(".net"));
        let dub = names(&[" Türkçe  dublaj"])?;
        let folder = "/media/movies/Film (2001) [tmdbid-5]/Film (2001) [tmdbid-5]";
        for (name, path, named, why) in [
            (
                "Türkçe Dublaj",
                format!("{folder} - Türkçe Dublaj.mkv"),
                true,
                "one of several",
            ),
            (
                "Film (2001) [tmdbid-5] - TÜRKÇE Dublaj",
                format!("{folder} - TÜRKÇE Dublaj.mkv"),
                true,
                "a lone file",
            ),
            (
                "x",
                format!("{folder}_Türkçe Dublaj.mkv"),
                true,
                "another delimiter",
            ),
            (
                "Orijinal",
                format!("{folder} - Orijinal.mkv"),
                false,
                "another label",
            ),
            (
                "Film (2001) [tmdbid-5]",
                format!("{folder}.mkv"),
                false,
                "no label",
            ),
            (
                "Dublaj",
                format!("{folder} - Türkçe Dublaj 2.mkv"),
                false,
                "a longer label",
            ),
            (
                "x",
                format!("{folder} - Extended - Türkçe Dublaj.mkv"),
                false,
                "a label that only ends so",
            ),
            (
                "x",
                format!("{folder} Türkçe Dublaj.mkv"),
                false,
                "not a version to Jellyfin",
            ),
            (
                "Türkçe Dublaj",
                String::from("/media/Türkçe Dublaj/Türkçe Dublaj.mkv"),
                false,
                "the title itself",
            ),
            (
                "Türkçe Dublaj",
                String::from("/media/Türkçe Dublaj (1995)/Türkçe Dublaj.mkv"),
                false,
                "the title without its year",
            ),
            (
                "x",
                String::from(r"D:\Films\Film (2001)\Film (2001) - Türkçe Dublaj.mkv"),
                true,
                "on Windows",
            ),
            ("Türkçe Dublaj", String::new(), true, "without a path"),
            (
                "Türkçe Dublaj",
                String::from("/elsewhere/Film - Türkçe Dublaj.mkv"),
                true,
                "grouped by hand",
            ),
            ("Film", String::new(), false, "nothing to go by"),
        ] {
            let source = json!({"Name": name, "Path": path});
            assert_eq!(dub.owns(&source, false), named, "{why}: {path}");
        }
        let part = json!({"Name": "Dub", "Path": "/m/Film (2001)/Film (2001) - EN-Dub.mkv"});
        assert!(!names(&["Dub"])?.owns(&part, false), "only a part");
        let apart = json!({"Name": "Dub", "Path": "/m/Other/Film (2001) - EN-Dub.mkv"});
        assert!(!names(&["Dub"])?.owns(&apart, false), "grouped by hand");
        assert!(names(&["EN-Dub"])?.owns(&part, false), "the whole label");
        Ok(())
    }

    #[test]
    fn episode_versions() -> Result<()> {
        let dub = names(&["Türkçe Dublaj", "Kids"])?;
        for (file, named) in [
            ("Show - S01E01 - Türkçe Dublaj", true),
            ("Show - S01E01 - Some Title - türkçe dublaj", true),
            ("Show - S01E01 - Kids", true),
            ("Show - S01E01 - The Kids", false),
            ("Show - S01E01 - Türkçe Dublaj Title", false),
            ("Show - S01E01", false),
        ] {
            let source = json!({"Name": file, "Path": format!("/tv/Show/Season 01/{file}.mkv")});
            assert_eq!(dub.owns(&source, true), named, "{file}");
        }
        Ok(())
    }

    /// The names Jellyfin 12.4 gives the versions of an episode that has two.
    #[test]
    fn episode_versions_by_their_whole_label() -> Result<()> {
        let dub = names(&["Dub"])?;
        for (file, name, named) in [
            ("Show - S01E01 - EN-Dub", "Dub", false),
            ("Show - S01E01 - Dub", "Dub", true),
            ("Show - S01E01-Dub", "Dub", true),
            ("Show - S01E01_Dub", "Dub", true),
            ("Show - s01e01.Dub", "Dub", true),
            ("Show - S01E01-E02_Dub", "Dub", true),
            ("Show - S01E01-02_Dub", "Dub", true),
            ("Show - 1x01.Dub", "Dub", true),
            ("Show - S01E01 - Part 2-Dub", "Dub", false),
            ("Show - S01E01 Dub", "S01E01 Dub", false),
            ("Dub", "Dub", false),
        ] {
            let source = json!({"Name": name, "Path": format!("/tv/Show/Season 01/{file}.mkv")});
            assert_eq!(dub.owns(&source, true), named, "{file}");
        }
        assert!(dub.owns(&json!({"Name": "Dub"}), true), "without a path");
        Ok(())
    }

    #[test]
    fn items() -> Result<()> {
        let dub = names(&["Dub"])?;
        let source = |label: &str| json!({"Name": label});
        let movie = |sources: Value| json!({"Type": "Movie", "MediaSources": sources});
        let both = movie(json!([source("Dub"), source("Other")]));
        assert_eq!(
            dub.without_named(both.clone()),
            Some(movie(json!([source("Other")]))),
            "the others are left"
        );
        assert_eq!(
            dub.without_named(movie(json!([source("Dub")]))),
            None,
            "none"
        );
        for item in [
            json!({"Type": "Movie"}),
            movie(json!([])),
            movie(Value::Null),
        ] {
            assert_eq!(dub.without_named(item.clone()), Some(item), "unknown");
        }
        assert_eq!(
            names(&[])?.without_named(both.clone()),
            Some(both),
            "no names"
        );
        Ok(())
    }

    /// An item as Jellyfin 12.4 lists it: the id of its first file, and the
    /// sources in the order given (as `id: label`, without a label for the
    /// file named after the title).
    fn listed(kind: &str, id: &str, sources: &[(&str, &str)], seconds: i64) -> Result<Item> {
        let stem = if kind == "Episode" {
            "/tv/Show/Season 01/Show - S01E01"
        } else {
            "/movies/Film (2001)/Film (2001)"
        };
        let sources: Vec<Value> = sources
            .iter()
            .map(|(id, label)| match *label {
                "" => json!({"Id": id, "Name": file_and_folder(&format!("{stem}.mkv")).0, "Path": format!("{stem}.mkv")}),
                label => json!({"Id": id, "Name": label, "Path": format!("{stem} - {label}.mkv")}),
            })
            .collect();
        let item = json!({
            "Id": id, "Type": kind, "MediaSources": sources,
            "UserData": {"PlaybackPositionTicks": seconds * 10_000_000, "Played": false},
        });
        Item::parse(&item, true).map_err(|e| anyhow::anyhow!("{e:?}"))
    }

    fn order(first: Option<&str>) -> Result<PlayOrder> {
        let settings = Settings::from_file_value(
            json!({
                "radarr": [{"id": 0, "isDefault": true}, {"id": 1, "buttonLabel": "Türkçe Dublaj"}, {"id": 2, "buttonLabel": "Kids"}],
                "sonarr": [{"id": 0, "isDefault": true}, {"id": 1, "buttonLabel": "Kids"}],
            }),
            None,
        )?;
        Ok(PlayOrder::new(&settings, first))
    }

    /// The versions as `id=name`, an unnamed one as `id=`.
    fn shown(order: &PlayOrder, item: &Item) -> Option<Vec<String>> {
        let versions = order.versions(item)?;
        let shown = |v: Version| format!("{}={}", v.id, v.name.unwrap_or_default());
        Some(versions.into_iter().map(shown).collect())
    }

    #[test]
    fn the_wanted_version_plays_first() -> Result<()> {
        let film = |sources, seconds| listed("Movie", "a", sources, seconds);
        let both = [("a", "Orijinal"), ("b", "Türkçe Dublaj")];
        let dubbed = [("a", "Türkçe Dublaj"), ("b", "Extended"), ("c", "Orijinal")];
        for (first, sources, expected, why) in [
            (
                None,
                &both[..],
                "a=Orijinal b=Türkçe Dublaj",
                "the library's order",
            ),
            (
                Some("standard"),
                &both,
                "a=Orijinal b=Türkçe Dublaj",
                "already first",
            ),
            (
                Some("standard"),
                &dubbed,
                "b=Extended a=Türkçe Dublaj c=Orijinal",
                "the first that is no server's, the others as they were",
            ),
            (
                Some("türkçe  dublaj"),
                &both,
                "b=Türkçe Dublaj a=Orijinal",
                "a server's, however it is spelled",
            ),
            (
                Some("Kids"),
                &both,
                "a=Orijinal b=Türkçe Dublaj",
                "this film lacks it",
            ),
            (
                Some("Gone"),
                &both,
                "a=Orijinal b=Türkçe Dublaj",
                "no server has it",
            ),
        ] {
            let versions = shown(&order(first)?, &film(sources, 0)?);
            assert_eq!(
                versions.map(|v| v.join(" ")).as_deref(),
                Some(expected),
                "{why}"
            );
        }
        let one = film(&[("a", "Orijinal")], 0)?;
        assert_eq!(order(Some("standard"))?.versions(&one), None, "one version");
        let unread = json!({"Id": "a", "Type": "Movie"});
        let unread = Item::parse(&unread, true).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(order(None)?.versions(&unread), None, "not asked for");
        Ok(())
    }

    #[test]
    fn a_half_watched_version_resumes() -> Result<()> {
        let both = [("a", "Orijinal"), ("b", "Türkçe Dublaj")];
        let resumed = listed("Movie", "a", &both, 60)?;
        assert_eq!(
            shown(&order(Some("Türkçe Dublaj"))?, &resumed),
            Some(vec!["a=Orijinal".to_owned(), "b=Türkçe Dublaj".to_owned()]),
            "the item itself is half watched"
        );
        let turned = [("b", "Türkçe Dublaj"), ("a", "Orijinal")];
        let kept = Some(vec!["b=Türkçe Dublaj".to_owned(), "a=Orijinal".to_owned()]);
        let standard = order(Some("standard"))?;
        let resumed = listed("Movie", "b", &turned, 60)?;
        assert_eq!(shown(&standard, &resumed), kept, "listed by its own id");
        let resumed = listed("Movie", "a", &turned, 0)?;
        assert_eq!(shown(&standard, &resumed), kept, "the film it belongs to");
        // Next Up goes on in the version watched before.
        let next = listed("Movie", "b", &turned, 0)?;
        assert_eq!(
            shown(&standard, &next),
            Some(vec!["a=Orijinal".to_owned(), "b=Türkçe Dublaj".to_owned()]),
            "not started yet"
        );
        Ok(())
    }

    #[test]
    fn episodes_go_by_the_series_servers() -> Result<()> {
        let episode = listed(
            "Episode",
            "a",
            &[("a", ""), ("b", "Kids"), ("c", "Türkçe Dublaj")],
            0,
        )?;
        assert_eq!(
            shown(&order(Some("Kids"))?, &episode)
                .map(|v| v.join(" "))
                .as_deref(),
            Some("b=Kids a= c=Türkçe Dublaj"),
            "a Sonarr server's; the file without a label is the standard one"
        );
        let named = listed("Episode", "b", &[("b", "Kids")], 0)?;
        assert!(order(None)?.named_only_episode(&named));
        assert!(!order(None)?.named_only_episode(&episode));
        let film_only = order(Some("Türkçe Dublaj"))?;
        assert_eq!(
            shown(&film_only, &episode).map(|v| v.join(" ")).as_deref(),
            Some("a= b=Kids c=Türkçe Dublaj"),
            "only a Radarr server has that name"
        );
        Ok(())
    }

    #[test]
    fn versions_are_told_apart() -> Result<()> {
        let item = listed("Movie", "a", &[("a", ""), ("b", "4K")], 0)?;
        assert_eq!(
            shown(&PlayOrder::default(), &item)
                .map(|v| v.join(" "))
                .as_deref(),
            Some("a=Film (2001) b=4K"),
            "without named servers as the library calls them"
        );
        let twice = json!({"Id": "a", "Type": "Movie", "MediaSources": [
            {"Id": "a", "Name": "Film A", "Path": "/m/Film A/Film A.mkv"},
            {"Id": "b", "Name": "Film B", "Path": "/m/Film B/Film B.mkv"},
        ]});
        let twice = Item::parse(&twice, true).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(
            shown(&order(None)?, &twice).map(|v| v.join(" ")).as_deref(),
            Some("a=Film A b=Film B"),
            "two files without a label"
        );
        Ok(())
    }

    #[test]
    fn the_longest_name_is_an_episodes() -> Result<()> {
        let both = names(&["Kids", "Dub - Kids"])?;
        let source =
            json!({"Name": "x", "Path": "/tv/Show/Season 01/Show - S01E01 - Dub - Kids.mkv"});
        let name = both.name_of(&source, true).map(|n| n.shown.as_str());
        assert_eq!(name, Some("Dub - Kids"), "not the one it ends with");
        Ok(())
    }
}
