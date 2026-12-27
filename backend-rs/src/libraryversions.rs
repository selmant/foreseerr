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

use serde_json::Value;

use crate::serviceslot::{button_label, opted_in, reads_as, servers_in};
use crate::settings::Settings;

/// What Jellyfin takes between a movie's folder name and the label.
const DELIMITERS: [char; 3] = ['-', '_', '.'];

/// The version names of one kind of server, as [`reads_as`] spells them.
#[derive(Debug, Clone, Default)]
pub struct NamedVersions(Vec<String>);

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
    let label = rest
        .strip_prefix(DELIMITERS)?
        .trim_start_matches(|c| c == ' ' || DELIMITERS.contains(&c));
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
                .map(reads_as)
                .collect(),
        )
    }

    /// Whether there is no named server: every version counts, and nobody
    /// has to ask for them.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn has(&self, label: &str) -> bool {
        self.0.iter().any(|name| name == label)
    }

    /// Whether the file of an episode is labelled with a version name.
    /// `file` is its name as [`reads_as`] spells it: `Show - S01E01 - Label`
    /// or `Show - S01E01 - Title - Label`, where only the end can be told to
    /// be a label, or `Show - S01E01_Label` with any of the delimiters.
    fn labels_episode(&self, file: &str) -> bool {
        self.0.iter().any(|name| {
            file.strip_suffix(name.as_str()).is_some_and(|rest| {
                rest.ends_with(" - ")
                    || rest
                        .strip_suffix(DELIMITERS)
                        .is_some_and(ends_with_episode_number)
            })
        })
    }

    /// Whether a media source of a movie, or of an episode, is a named
    /// server's.
    fn owns(&self, source: &Value, episode: bool) -> bool {
        let text = |key: &str| source.get(key).and_then(Value::as_str).unwrap_or_default();
        let path = text("Path");
        let name = reads_as(text("Name"));
        if path.is_empty() {
            return self.has(&name);
        }
        // Where there is a file, `Name` alone isn't enough. It can be a part
        // of the label: of "EN-Dub" and "EN-Sub" Jellyfin leaves out what
        // they share. And a file without a label is named after itself,
        // which a title can have in common with a version.
        let file = reads_as(file_and_folder(path).0);
        if episode {
            return self.labels_episode(&file);
        }
        movie_label(path).map_or_else(
            // Grouped by hand from another folder.
            || self.has(&name) && file.ends_with(&format!(" - {name}")),
            |label| self.has(&label),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(labels: &[&str]) -> anyhow::Result<NamedVersions> {
        let mut servers = vec![json!({"id": 0, "isDefault": true, "buttonLabel": "Main"})];
        servers.extend(labels.iter().map(|l| json!({"id": 1, "buttonLabel": l})));
        let settings = Settings::from_file_value(json!({ "radarr": servers }), None)?;
        assert!(NamedVersions::of(&settings, "/sonarr").is_empty(), "kinds");
        Ok(NamedVersions::of(&settings, "/radarr"))
    }

    /// Names and paths as Jellyfin 12.4 answers them.
    #[test]
    fn movie_versions() -> anyhow::Result<()> {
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
    fn episode_versions() -> anyhow::Result<()> {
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
    fn episode_versions_by_their_whole_label() -> anyhow::Result<()> {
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
    fn items() -> anyhow::Result<()> {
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
}
