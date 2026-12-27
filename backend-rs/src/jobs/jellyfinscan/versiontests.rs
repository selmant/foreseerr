//! Whole scans of a library that also holds the files of named servers.

use super::*;

use serde_json::json;

use crate::fakejellyfin::{movie, remember_show, series, Kit, DUB, SCANS};

/// TMDB ids of these tests alone: the answers are cached for the process.
const MERGED: i64 = 9_930_001;
const DUB_ONLY: i64 = 9_930_002;
const PLAIN: i64 = 9_930_003;
const OTHER: i64 = 9_930_004;
const SHOW: i64 = 9_930_011;
const DUB_SHOW: i64 = 9_930_012;

fn films() -> Vec<Value> {
    let hd = 1920;
    vec![
        movie(
            "merged",
            MERGED,
            "Both (2001)",
            &[
                ("Both (2001) - Orijinal", hd),
                (&format!("Both (2001) - {DUB}"), hd),
            ],
        ),
        movie(
            "dub",
            DUB_ONLY,
            "Dub (2002)",
            &[(&format!("Dub (2002) - {DUB}"), hd)],
        ),
        movie("plain", PLAIN, "Plain (2003)", &[("Plain (2003)", hd)]),
        movie(
            "other",
            OTHER,
            "Other (2004)",
            &[("Other (2004) - Extended", hd)],
        ),
    ]
}

/// A show whose first season has one episode in both versions, one only
/// dubbed and one without a label, and whose second is only dubbed; and a
/// show that is only dubbed.
fn shows() -> Vec<Value> {
    remember_show(SHOW, &[3, 2]);
    remember_show(DUB_SHOW, &[2]);
    let dub = format!(" - {DUB}");
    let titled = format!(" - Some Title - {DUB}");
    let mut items = series(
        "show",
        SHOW,
        &[
            &[&[" - Orijinal", &dub], &[&dub], &[""]],
            &[&[&dub], &[&titled]],
        ],
    );
    items.extend(series("dub-show", DUB_SHOW, &[&[&[&dub], &[&titled]]]));
    items
}

async fn scan(kit: &Kit, recent: bool) -> Result<()> {
    let _alone = SCANS.lock().await;
    let job = kit.job()?;
    if recent {
        run_recent(&job).await
    } else {
        run_full(&job).await
    }
}

async fn scanned(tag: &str, named: bool, recent: bool, items: Vec<Value>) -> Result<Kit> {
    let kit = Kit::new(tag, named, items).await?;
    scan(&kit, recent).await?;
    Ok(kit)
}

#[tokio::test]
async fn a_film_only_a_named_server_has_is_not_available() -> Result<()> {
    for recent in [false, true] {
        let tag = format!("jf-films-{recent}");
        let kit = scanned(&tag, true, recent, films()).await?;
        assert_eq!(
            kit.titles().await?,
            [
                format!("{MERGED}=5/1*"),
                format!("{PLAIN}=5/1*"),
                format!("{OTHER}=5/1*"),
            ],
            "recent: {recent}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn episodes_only_a_named_server_has_are_not_counted() -> Result<()> {
    for recent in [false, true] {
        let tag = format!("jf-shows-{recent}");
        let kit = scanned(&tag, true, recent, shows()).await?;
        assert_eq!(
            kit.titles().await?,
            [format!("{SHOW}=4/1* 1=4 2=1")],
            "recent: {recent}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn without_a_named_server_nothing_changes() -> Result<()> {
    let mut items = films();
    items.extend(shows());
    let kit = scanned("jf-unnamed", false, false, items.clone()).await?;
    assert_eq!(
        kit.titles().await?,
        [
            format!("{MERGED}=5/1*"),
            format!("{DUB_ONLY}=5/1*"),
            format!("{PLAIN}=5/1*"),
            format!("{OTHER}=5/1*"),
            format!("{SHOW}=5/1* 1=5 2=5"),
            format!("{DUB_SHOW}=5/1* 1=5"),
        ],
        "every version counts"
    );
    let details = "&userId=admin&EnableUserData=true&fields=ProviderIds,Overview,Genres,ProductionYear,DateCreated,PremiereDate,RunTimeTicks,RecursiveItemCount,MediaSources,Width,Height,IsHD";
    let mut expected = vec![String::from("/Items?SortBy=SortName&SortOrder=Ascending&IncludeItemTypes=Series,Movie,Others&Recursive=true&StartIndex=0&ParentId=lib&collapseBoxSetItems=false")];
    for id in ["merged", "dub", "plain", "other", "show", "dub-show"] {
        expected.push(format!("/Items?ids={id}{details}"));
    }
    for (id, seasons) in [("show", 2), ("dub-show", 1)] {
        expected.push(format!(
            "/Shows/{id}/Seasons?userId=admin&EnableUserData=true&Fields=ProviderIds,Overview"
        ));
        for season in 1..=seasons {
            expected.push(format!("/Shows/{id}/Episodes?seasonId={id}-s{season}&userId=admin&EnableUserData=true&Fields=ProviderIds,Overview"));
        }
    }
    expected.sort();
    assert_eq!(kit.jellyfin.calls(), expected, "the requests as they were");

    // A named server adds a field to the episode lists, never a request.
    let named = scanned("jf-named", true, false, items).await?;
    let widened: Vec<String> = expected
        .iter()
        .map(|call| {
            if call.contains("/Episodes") {
                call.replace("Fields=", "Fields=MediaSources,")
            } else {
                call.clone()
            }
        })
        .collect();
    assert_eq!(named.jellyfin.calls(), widened, "one field more");
    Ok(())
}

#[tokio::test]
async fn each_kind_has_its_own_named_servers() -> Result<()> {
    let mut items = films();
    items.extend(shows());
    let mut kit = Kit::new("jf-kinds", true, items).await?;
    kit.set(
        "sonarr",
        json!([{ "id": 0, "isDefault": true, "is4k": false }]),
    );
    scan(&kit, false).await?;
    assert_eq!(
        kit.titles().await?,
        [
            format!("{MERGED}=5/1*"),
            format!("{PLAIN}=5/1*"),
            format!("{OTHER}=5/1*"),
            format!("{SHOW}=5/1* 1=5 2=5"),
            format!("{DUB_SHOW}=5/1* 1=5"),
        ],
        "a named Radarr says nothing about series"
    );
    Ok(())
}

/// Titles found before the named server was, or asked for in the original.
#[tokio::test]
async fn a_scan_takes_nothing_away() -> Result<()> {
    let mut items = films();
    items.extend(shows());
    let kit = Kit::new("jf-kept", true, items).await?;
    let db = &kit.scratch.db;
    db.execute(
        &format!(
            r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "jellyfinMediaId") VALUES
                (1, 'movie', {DUB_ONLY}, 5, 'dub'), (2, 'tv', {SHOW}, 5, 'show'), (3, 'tv', {DUB_SHOW}, 3, NULL)"#
        ),
        &[],
    )
    .await?;
    db.execute(
        r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (1, 5, 2), (2, 5, 2), (1, 3, 3)"#,
        &[],
    )
    .await?;
    scan(&kit, false).await?;
    assert_eq!(
        kit.titles().await?,
        [
            format!("{MERGED}=5/1*"),
            format!("{DUB_ONLY}=5/1*"),
            format!("{PLAIN}=5/1*"),
            format!("{OTHER}=5/1*"),
            format!("{SHOW}=5/1* 1=5 2=5"),
            format!("{DUB_SHOW}=3/1 1=3"),
        ],
        "available stays available, a requested original stays requested"
    );
    Ok(())
}

/// The second season exists only as the named version; its original was
/// asked for.
#[tokio::test]
async fn a_requested_season_stays_requested() -> Result<()> {
    for recent in [false, true] {
        for (named, season) in [(true, 3), (false, 5)] {
            let kit = Kit::new(&format!("jf-asked-{recent}-{named}"), named, shows()).await?;
            let db = &kit.scratch.db;
            db.execute(
                &format!(
                    r#"INSERT INTO "media" ("id", "mediaType", "tmdbId", "status", "jellyfinMediaId") VALUES (2, 'tv', {SHOW}, 4, 'show')"#
                ),
                &[],
            )
            .await?;
            db.execute(
                r#"INSERT INTO "season" ("seasonNumber", "status", "mediaId") VALUES (1, 4, 2), (2, 3, 2)"#,
                &[],
            )
            .await?;
            scan(&kit, recent).await?;
            let titles = kit.titles().await?;
            let first = if named { "4/1* 1=4" } else { "5/1* 1=5" };
            assert_eq!(
                titles.first(),
                Some(&format!("{SHOW}={first} 2={season}")),
                "recent: {recent}, named: {named}"
            );
        }
    }
    Ok(())
}

/// Jellyfin leaves the versions out: they can't be told apart, so the title
/// counts as it did before named servers.
#[tokio::test]
async fn an_answer_without_versions_counts_as_before() -> Result<()> {
    let mut items = shows();
    for item in &mut items {
        if let Some(map) = item.as_object_mut() {
            map.shift_remove("MediaSources");
        }
    }
    let kit = scanned("jf-sourceless", true, false, items).await?;
    assert_eq!(
        kit.titles().await?,
        [
            format!("{SHOW}=5/1* 1=5 2=5"),
            format!("{DUB_SHOW}=5/1* 1=5")
        ],
        "counted"
    );
    Ok(())
}

#[tokio::test]
async fn a_named_version_lends_no_quality_to_the_others() -> Result<()> {
    let film = |id: &str, tmdb: i64, original: i64, dub: i64| {
        movie(
            id,
            tmdb,
            "Both (2001)",
            &[
                ("Both (2001) - Orijinal", original),
                (&format!("Both (2001) - {DUB}"), dub),
            ],
        )
    };
    let items = vec![
        film("hd", MERGED, 1920, 3840),
        film("uhd", DUB_ONLY, 3840, 1920),
    ];
    let mut kit = Kit::new("jf-4k", true, items).await?;
    kit.set(
        "radarr",
        json!([
            { "id": 0, "isDefault": true, "is4k": false },
            { "id": 1, "isDefault": true, "is4k": true },
            { "id": 2, "isDefault": false, "is4k": false, "buttonLabel": DUB },
        ]),
    );
    scan(&kit, false).await?;
    assert_eq!(
        kit.titles().await?,
        [format!("{MERGED}=5/1*"), format!("{DUB_ONLY}=1/5")],
        "each has its original's quality only"
    );
    Ok(())
}

#[tokio::test]
async fn a_named_hd_source_beside_uhd_keeps_a_standard_request() -> Result<()> {
    const MIXED: i64 = 9_930_013;
    remember_show(MIXED, &[1]);
    let mut items = series("mixed", MIXED, &[&[&[" - Original", &format!(" - {DUB}")]]]);
    let width = items
        .iter_mut()
        .find_map(|item| item.pointer_mut("/MediaSources/0/MediaStreams/0/Width"))
        .ok_or_else(|| anyhow::anyhow!("missing UHD fixture"))?;
    *width = json!(3840);
    let mut kit = Kit::new("mixed-hd-uhd", true, items).await?;
    kit.set(
        "sonarr",
        json!([
            {"id":0,"isDefault":true,"is4k":false},
            {"id":1,"isDefault":true,"is4k":true},
            {"id":2,"isDefault":false,"is4k":false,"buttonLabel":DUB}
        ]),
    );
    let db = &kit.scratch.db;
    db.execute(&format!(r#"INSERT INTO "media" ("id","mediaType","tmdbId","status","jellyfinMediaId") VALUES (2,'tv',{MIXED},3,'mixed')"#), &[]).await?;
    db.execute(
        r#"INSERT INTO "season" ("seasonNumber","status","mediaId") VALUES (1,3,2)"#,
        &[],
    )
    .await?;
    scan(&kit, false).await?;
    assert_eq!(
        db.scalar(
            r#"SELECT CAST("status" AS BIGINT) FROM "season" WHERE "mediaId" = 2"#,
            &[]
        )
        .await?,
        3
    );
    assert_eq!(
        db.scalar(
            r#"SELECT CAST("status4k" AS BIGINT) FROM "season" WHERE "mediaId" = 2"#,
            &[]
        )
        .await?,
        5
    );
    Ok(())
}
