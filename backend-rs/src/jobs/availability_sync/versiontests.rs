//! Whole syncs with a library that also holds the files of named servers.

use super::*;

use serde_json::json;

use crate::fakearr::FakeArr;
use crate::fakejellyfin::{
    in_box_set, in_library, movie, of_width, remember_show, series, Kit, DUB,
};

/// TMDB ids of these tests alone: the answers are cached for the process.
const FILM: i64 = 9_940_001;
const SHOW: i64 = 9_940_011;

fn dub() -> String {
    format!(" - {DUB}")
}

fn film(id: &str, labels: &[&str]) -> Value {
    let names: Vec<String> = labels.iter().map(|l| format!("Film (2001){l}")).collect();
    let files: Vec<(&str, i64)> = names.iter().map(|n| (n.as_str(), 1920)).collect();
    movie(id, FILM, "Film (2001)", &files)
}

/// Without a Radarr or Sonarr that has the titles: the film available as
/// item `film`, the show and its two seasons as item `show`.
async fn synced(tag: &str, named: bool, items: Vec<Value>) -> Result<Kit> {
    let kit = seeded(tag, named, items).await?;
    sync(&kit.job()?).await?;
    Ok(kit)
}

async fn seeded(tag: &str, named: bool, items: Vec<Value>) -> Result<Kit> {
    remember_show(SHOW, &[2, 1]);
    let kit = Kit::new(tag, named, items).await?;
    let db = &kit.scratch.db;
    db.execute(
        &format!(
            r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "jellyfinMediaId") VALUES (1, 'movie', {FILM}, 5, 'film'), (2, 'tv', {SHOW}, 5, 'show')"#
        ),
        &[],
    )
    .await?;
    db.execute(
        r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (1, 5, 2), (2, 5, 2)"#,
        &[],
    )
    .await?;
    Ok(kit)
}

fn kept() -> [String; 2] {
    [format!("{FILM}=5/1*"), format!("{SHOW}=5/1* 1=5 2=5")]
}

fn library(film: Value, show: Vec<Value>) -> Vec<Value> {
    let mut items = vec![film];
    items.extend(show);
    items
}

#[tokio::test]
async fn titles_only_a_named_server_has_are_let_go() -> Result<()> {
    let dub = dub();
    let items = library(
        film("film", &[&dub]),
        series("show", SHOW, &[&[&[&dub], &[&dub]], &[&[&dub]]]),
    );
    let kit = synced("sync-dub", true, items.clone()).await?;
    assert_eq!(
        kit.titles().await?,
        [format!("{FILM}=7/1"), format!("{SHOW}=7/1 1=7 2=7")],
        "the original can be requested"
    );
    let kit = synced("sync-dub-unnamed", false, items).await?;
    assert_eq!(kit.titles().await?, kept(), "without a named server");
    Ok(())
}

#[tokio::test]
async fn a_season_only_a_named_server_has_is_let_go() -> Result<()> {
    let dub = dub();
    let items = library(
        film("film", &[" - Orijinal", &dub]),
        series(
            "show",
            SHOW,
            &[&[&[" - Orijinal", &dub], &[&dub]], &[&[&dub]]],
        ),
    );
    let kit = synced("sync-season", true, items).await?;
    assert_eq!(
        kit.titles().await?,
        [format!("{FILM}=5/1*"), format!("{SHOW}=4/1* 1=4 2=7")],
        "the first season still has an original of one episode"
    );
    Ok(())
}

/// A film with an original, and a show whose first season has an original
/// of its first episode only.
fn partly_dubbed() -> Vec<Value> {
    let dub = dub();
    library(
        film("film", &[""]),
        series(
            "show",
            SHOW,
            &[&[&[" - Orijinal", &dub], &[&dub]], &[&[""]]],
        ),
    )
}

#[tokio::test]
async fn a_season_with_some_originals_is_partly_available() -> Result<()> {
    let kit = synced("sync-partial", true, partly_dubbed()).await?;
    let partial = [format!("{FILM}=5/1*"), format!("{SHOW}=4/1* 1=4 2=5")];
    assert_eq!(kit.titles().await?, partial, "as a first scan finds it");
    sync(&kit.job()?).await?;
    assert_eq!(kit.titles().await?, partial, "and it stays so");
    let kit = synced("sync-partial-unnamed", false, partly_dubbed()).await?;
    assert_eq!(kit.titles().await?, kept(), "without a named server");

    // The rest of the originals is in another enabled library, or that
    // library has the same one again.
    for (n, second, expected) in [(0, "", kept()), (1, dub().as_str(), partial.clone())] {
        let mut items = partly_dubbed();
        items.extend(series("show-b", SHOW, &[&[&[""], &[second]]]));
        let kit = synced(&format!("sync-partial-two-{n}"), true, items).await?;
        assert_eq!(kit.titles().await?, expected, "second episode {second:?}");
    }

    // TMDB lists no more episodes than there are originals: a scan would
    // make the season available again.
    remember_show(SHOW + 1, &[1, 1]);
    let kit = seeded("sync-partial-extra", true, partly_dubbed()).await?;
    let db = &kit.scratch.db;
    let other = format!(
        r#"UPDATE "media" SET "tmdbId" = {} WHERE "id" = 2"#,
        SHOW + 1
    );
    db.execute(&other, &[]).await?;
    sync(&kit.job()?).await?;
    assert_eq!(
        kit.titles().await?,
        [format!("{FILM}=5/1*"), format!("{}=5/1* 1=5 2=5", SHOW + 1)],
        "an episode TMDB doesn't know"
    );
    Ok(())
}

/// The default Sonarr has the originals Jellyfin doesn't show yet.
#[tokio::test]
async fn a_season_the_default_sonarr_has_stays_available() -> Result<()> {
    for (files, season) in [(2, 5), (1, 4)] {
        let sonarr = FakeArr::start(vec![json!({
            "id": 7, "tvdbId": 70, "title": "Show",
            "statistics": { "episodeFileCount": files },
            "seasons": [{
                "seasonNumber": 1, "monitored": true,
                "statistics": { "episodeFileCount": files, "totalEpisodeCount": 2 },
            }],
        })])
        .await?;
        let tag = format!("sync-partial-sonarr-{files}");
        let mut kit = seeded(&tag, true, partly_dubbed()).await?;
        kit.set(
            "sonarr",
            json!([sonarr.entry(0, None), sonarr.entry(1, Some(DUB))]),
        );
        let link = r#"UPDATE "media" SET "tvdbId" = 70, "serviceId" = 0, "externalServiceId" = 7 WHERE "id" = 2"#;
        kit.scratch.db.execute(link, &[]).await?;
        sync(&kit.job()?).await?;
        assert_eq!(
            kit.titles().await?,
            [
                format!("{FILM}=5/1*"),
                format!("{SHOW}={season}/1* 1={season} 2=5")
            ],
            "{files} of 2 files"
        );
    }
    Ok(())
}

/// The library of the named server's files has no labels and is disabled,
/// as the documentation says.
#[tokio::test]
async fn a_disabled_library_speaks_for_nothing() -> Result<()> {
    let items = || {
        library(
            film("film-new", &[""]),
            series("show-new", SHOW, &[&[&[""], &[""]], &[&[""]]]),
        )
    };
    let kit = synced("sync-disabled", true, in_library("off", items())).await?;
    assert_eq!(
        kit.titles().await?,
        [format!("{FILM}=7/1"), format!("{SHOW}=7/1 1=7 2=7")],
        "the originals are gone"
    );
    let kit = synced("sync-enabled", true, in_library("lib", items())).await?;
    assert_eq!(kit.titles().await?, kept(), "in the enabled one they count");
    Ok(())
}

/// With a 4K server of each kind, both titles available in both qualities:
/// in standard quality as `film` and `show`, in 4K as `film4k` and `show4k`.
async fn synced_4k(tag: &str, items: Vec<Value>) -> Result<Vec<String>> {
    let mut kit = seeded(tag, true, items).await?;
    let servers = json!([
        { "id": 0, "isDefault": true, "is4k": false },
        { "id": 1, "isDefault": true, "is4k": true },
        { "id": 2, "isDefault": false, "is4k": false, "buttonLabel": DUB },
    ]);
    kit.set("radarr", servers.clone());
    kit.set("sonarr", servers);
    for sql in [
        r#"UPDATE "media" SET "status4k" = 5, "jellyfinMediaId4k" = "jellyfinMediaId" || '4k'"#,
        r#"UPDATE "season" SET "status4k" = 5"#,
    ] {
        kit.scratch.db.execute(sql, &[]).await?;
    }
    sync(&kit.job()?).await?;
    kit.titles().await
}

fn originals(film_id: &str, show_id: &str, width: i64) -> Vec<Value> {
    of_width(
        width,
        library(
            film(film_id, &[""]),
            series(show_id, SHOW, &[&[&[""], &[""]], &[&[""]]]),
        ),
    )
}

#[tokio::test]
async fn one_quality_does_not_keep_the_other() -> Result<()> {
    let both = [format!("{FILM}=5/5*"), format!("{SHOW}=5/5* 1=5/5 2=5/5")];
    let with = |a: Vec<Value>, b: Vec<Value>| [a, b].concat();
    let hd = || originals("film", "show", 1920);
    let uhd = || originals("film4k", "show4k", 3840);
    assert_eq!(synced_4k("sync-both", with(hd(), uhd())).await?, both);
    assert_eq!(
        synced_4k("sync-no-4k", hd()).await?,
        [format!("{FILM}=5/7*"), format!("{SHOW}=5/7* 1=5/7 2=5/7")],
        "the 4K copies are gone"
    );
    assert_eq!(
        synced_4k("sync-no-hd", uhd()).await?,
        [format!("{FILM}=7/5"), format!("{SHOW}=7/5 1=7/5 2=7/5")],
        "the standard copies are gone"
    );
    let moved = originals("film4k-new", "show4k-new", 3840);
    assert_eq!(
        synced_4k("sync-moved-4k", with(hd(), moved)).await?,
        both,
        "the 4K copies have other ids"
    );
    // Jellyfin hasn't looked into the new files yet.
    let mut unread = originals("film-new", "show-new", 1920);
    for item in &mut unread {
        for source in item
            .get_mut("MediaSources")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(map) = source.as_object_mut() {
                map.shift_remove("MediaStreams");
            }
        }
    }
    assert_eq!(
        synced_4k("sync-unread", with(hd(), unread)).await?,
        both,
        "they can be the 4K copies"
    );
    Ok(())
}

/// The item of each quality has the original in standard quality and the
/// named version in `width`.
fn beside_a_dub(width: i64) -> Vec<Value> {
    let widths = |item: Value, two: &[i64]| {
        let mut item = item;
        for (source, width) in item
            .get_mut("MediaSources")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .zip(two)
        {
            if let Some(map) = source.as_object_mut() {
                let video = json!([{ "Type": "Video", "Width": width }]);
                map.insert(String::from("MediaStreams"), video);
            }
        }
        item
    };
    let dub = dub();
    let both: &[&str] = &[" - Orijinal", &dub];
    let mut items = Vec::new();
    for id in ["", "4k"] {
        items.extend(library(
            film(&format!("film{id}"), both),
            series(&format!("show{id}"), SHOW, &[&[both, both], &[both]]),
        ));
    }
    items
        .into_iter()
        .map(|item| widths(item, &[1920, width]))
        .collect()
}

#[tokio::test]
async fn a_named_version_keeps_no_quality() -> Result<()> {
    assert_eq!(
        synced_4k("sync-dub-4k", beside_a_dub(3840)).await?,
        [format!("{FILM}=5/7*"), format!("{SHOW}=5/7* 1=5/7 2=5/7")],
        "only the named version is in 4K"
    );
    assert_eq!(
        synced_4k("sync-dub-hd", beside_a_dub(1920)).await?,
        [format!("{FILM}=5/5*"), format!("{SHOW}=5/5* 1=5/5 2=5/5")],
        "it never was: the items count as before"
    );
    Ok(())
}

/// Jellyfin groups films into collections, and the original is in one.
#[tokio::test]
async fn an_original_in_a_box_set_is_found() -> Result<()> {
    let items = library(
        in_box_set(film("film-new", &[""])),
        series("show", SHOW, &[&[&[""], &[""]], &[&[""]]]),
    );
    let kit = synced("sync-box-set", true, items).await?;
    assert_eq!(kit.titles().await?, kept(), "listed by itself");
    Ok(())
}

/// The versions of a title are one item under the id of whichever sorts
/// first, so the stored id can stop to exist; or the stored id is the
/// named version's in one library and the original is in another.
#[tokio::test]
async fn an_original_under_another_id_keeps_its_title() -> Result<()> {
    let dub = dub();
    let originals = library(
        film("film-new", &[" - Orijinal", &dub]),
        series(
            "show-new",
            SHOW,
            &[&[&[""], &[""]], &[&[" - Orijinal", &dub]]],
        ),
    );
    let kit = synced("sync-moved", true, originals.clone()).await?;
    assert_eq!(kit.titles().await?, kept(), "the stored id is gone");

    let mut both = library(
        film("film", &[&dub]),
        series("show", SHOW, &[&[&[&dub], &[&dub]], &[&[&dub]]]),
    );
    both.extend(originals.clone());
    let kit = synced("sync-two-libraries", true, both).await?;
    assert_eq!(kit.titles().await?, kept(), "the stored id is the dub's");

    let kit = synced("sync-moved-unnamed", false, originals).await?;
    assert_eq!(
        kit.titles().await?,
        [format!("{FILM}=7/1"), format!("{SHOW}=7/1 1=7 2=7")],
        "without a named server the stored id decides, as before"
    );
    Ok(())
}

#[tokio::test]
async fn a_missing_answer_takes_nothing_away() -> Result<()> {
    let dub = dub();
    let dubbed = library(
        film("film", &[&dub]),
        series("show", SHOW, &[&[&[&dub], &[&dub]], &[&[&dub]]]),
    );
    let mut sourceless = dubbed.clone();
    for item in &mut sourceless {
        if let Some(map) = item.as_object_mut() {
            map.shift_remove("MediaSources");
        }
    }
    let kit = synced("sync-sourceless", true, sourceless).await?;
    assert_eq!(kit.titles().await?, kept(), "no versions in the answer");

    let mut moved = dubbed.clone();
    moved.extend(library(
        film("film-new", &[" - Orijinal"]),
        series("show-new", SHOW, &[&[&[""], &[""]], &[&[""]]]),
    ));
    for (n, (text, status)) in [
        ("IncludeItemTypes=", 503),
        ("ids=film-new", 503),
        ("ids=film-new", 500),
        ("/Shows/show-new/Seasons", 503),
        ("/Shows/show-new/Episodes", 503),
        ("ids=", 500),
    ]
    .into_iter()
    .enumerate()
    {
        let kit = seeded(&format!("sync-failed-{n}"), true, moved.clone()).await?;
        kit.jellyfin.fail(text, status);
        run(&kit.job()?).await?;
        assert_eq!(kit.titles().await?, kept(), "{text} answered {status}");
    }
    // Only the named versions are listed, and the stored items don't answer.
    let kit = seeded("sync-failed-stored", true, dubbed).await?;
    kit.jellyfin.fail("ids=", 500);
    run(&kit.job()?).await?;
    assert_eq!(kit.titles().await?, kept(), "a fault isn't an answer");
    Ok(())
}

/// Jellyfin answers without an error, but not with everything.
#[tokio::test]
async fn a_short_answer_takes_nothing_away() -> Result<()> {
    let dub = dub();
    let dubbed = library(
        film("film", &[&dub]),
        series("show", SHOW, &[&[&[&dub], &[&dub]], &[&[&dub]]]),
    );
    for (n, (text, body)) in [
        ("IncludeItemTypes=", json!({})),
        (
            "IncludeItemTypes=",
            json!({ "Items": null, "TotalRecordCount": 0 }),
        ),
        (
            "IncludeItemTypes=",
            json!({ "Items": [], "TotalRecordCount": 2 }),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let kit = seeded(&format!("sync-short-{n}"), true, dubbed.clone()).await?;
        kit.jellyfin.reply(text, body.clone());
        sync(&kit.job()?).await?;
        assert_eq!(kit.titles().await?, kept(), "{text} answered {body}");
    }
    // The show's own lists; the film is let go meanwhile.
    for (n, (text, body)) in [
        ("/Seasons", json!({})),
        ("/Seasons", json!({ "Items": [], "TotalRecordCount": 2 })),
        ("/Episodes", json!({})),
        ("/Episodes", json!({ "Items": [], "TotalRecordCount": 2 })),
    ]
    .into_iter()
    .enumerate()
    {
        let kit = seeded(&format!("sync-short-show-{n}"), true, dubbed.clone()).await?;
        kit.jellyfin.reply(text, body.clone());
        sync(&kit.job()?).await?;
        let [_, show] = kept();
        assert_eq!(
            kit.titles().await?,
            [format!("{FILM}=7/1"), show],
            "{text} answered {body}"
        );
    }
    // The item with the stored id, which is in a disabled library now.
    let kit = seeded("sync-short-item", true, in_library("off", dubbed)).await?;
    kit.jellyfin.reply("ids=", json!({}));
    sync(&kit.job()?).await?;
    assert_eq!(kit.titles().await?, kept(), "ids answered nothing");
    Ok(())
}

#[tokio::test]
async fn the_requests_stay_as_they_were() -> Result<()> {
    let items = library(
        film("film", &[""]),
        series("show", SHOW, &[&[&[""], &[""]], &[&[""]]]),
    );
    let details = "&userId=admin&EnableUserData=true&fields=ProviderIds,Overview,Genres,ProductionYear,DateCreated,PremiereDate,RunTimeTicks,RecursiveItemCount,MediaSources,Width,Height,IsHD";
    let expected = |fields: &str| {
        let mut calls = vec![
            String::from("/System/Info"),
            format!("/Items?ids=film{details}"),
            format!("/Items?ids=show{details}"),
            String::from(
                "/Shows/show/Seasons?userId=admin&EnableUserData=true&Fields=ProviderIds,Overview",
            ),
        ];
        for season in 1..=2 {
            calls.push(format!("/Shows/show/Episodes?seasonId=show-s{season}&userId=admin&EnableUserData=true&Fields={fields}"));
        }
        calls.sort();
        calls
    };
    let kit = synced("sync-calls", false, items.clone()).await?;
    assert_eq!(
        kit.jellyfin.calls(),
        expected("ProviderIds,Overview"),
        "without a named server"
    );
    let kit = synced("sync-calls-named", true, items).await?;
    assert_eq!(
        kit.jellyfin.calls(),
        expected("MediaSources,ProviderIds,Overview"),
        "with one, no request more"
    );
    assert_eq!(kit.titles().await?, kept(), "and the titles are kept");
    Ok(())
}
