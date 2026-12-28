//! Where a user's requests go.
//!
//! An admin decides per user and media type which copies of a title a
//! request asks for: the standard one, those of labelled servers
//! (`crate::serviceslot`), or several of them. `user.requestTargets` holds
//! a user's own choice, `main.defaultRequestTargets` the one for everybody
//! else, and without either it is the standard copy.
//!
//! A target is stored and sent as `"standard"` or the id of a labelled
//! server, and is a [`Slot`] here, never the 4K one: 4K is asked for
//! explicitly.

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use crate::db::Bind;
use crate::jobs::syncutil::Tx;
use crate::serviceslot::{self, Slot};
use crate::settings::Settings;

/// The media types with targets, as `mediaType` names them.
pub const MEDIA_TYPES: [&str; 2] = ["movie", "tv"];

/// How the standard copy is written.
const STANDARD: &str = "standard";

/// The targets of each media type; `None` follows the default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Targets {
    movie: Option<Vec<Slot>>,
    tv: Option<Vec<Slot>>,
}

fn target_json(slot: Slot) -> Value {
    match slot {
        Slot::Service(id) => Value::from(id),
        Slot::Standard | Slot::Uhd => Value::from(STANDARD),
    }
}

fn target(value: &Value) -> Option<Slot> {
    if value.as_str() == Some(STANDARD) {
        return Some(Slot::Standard);
    }
    value
        .as_f64()
        .and_then(crate::librarymap::safe_integer)
        .filter(|id| *id >= 0)
        .map(Slot::Service)
}

/// In the order the requests are made: the standard copy first, as its
/// request answers for the others, then the servers by id.
fn in_order(mut targets: Vec<Slot>) -> Vec<Slot> {
    targets.sort_by_key(|slot| match slot {
        Slot::Service(id) => (true, *id),
        Slot::Standard | Slot::Uhd => (false, 0),
    });
    targets.dedup();
    targets
}

/// Whether a target exists: the standard copy always, a server while it is
/// configured and labelled.
fn exists(servers: &[Value], slot: Slot) -> bool {
    match slot {
        Slot::Service(id) => serviceslot::labelled(servers, id).is_some(),
        Slot::Standard | Slot::Uhd => true,
    }
}

/// The `{ movie, tv }` of these targets.
fn json_of(of: impl Fn(&str) -> Value) -> Value {
    Value::Object(
        MEDIA_TYPES
            .into_iter()
            .map(|kind| (kind.to_owned(), of(kind)))
            .collect(),
    )
}

fn list_json(targets: &[Slot]) -> Value {
    Value::Array(targets.iter().copied().map(target_json).collect())
}

impl Targets {
    fn from_value(value: &Value) -> Self {
        let list = |kind: &str| {
            let list: Vec<Slot> = value
                .get(kind)?
                .as_array()?
                .iter()
                .filter_map(target)
                .collect();
            (!list.is_empty()).then(|| in_order(list))
        };
        Self {
            movie: list("movie"),
            tv: list("tv"),
        }
    }

    /// `user.requestTargets` as stored; what can't be read is no choice.
    #[must_use]
    pub fn stored(text: Option<&str>) -> Self {
        text.and_then(|text| serde_json::from_str(text).ok())
            .map(|value: Value| Self::from_value(&value))
            .unwrap_or_default()
    }

    /// The text to store, `None` without any choice.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        MEDIA_TYPES
            .iter()
            .any(|kind| self.of(kind).is_some())
            .then(|| self.json().to_string())
    }

    fn of(&self, media_type: &str) -> Option<&[Slot]> {
        if media_type == "movie" {
            self.movie.as_deref()
        } else {
            self.tv.as_deref()
        }
    }

    fn set(&mut self, media_type: &str, targets: Option<Vec<Slot>>) {
        if media_type == "movie" {
            self.movie = targets;
        } else {
            self.tv = targets;
        }
    }

    fn json(&self) -> Value {
        json_of(|kind| self.of(kind).map_or(Value::Null, list_json))
    }

    /// Only the targets that exist in `doc`, the settings document.
    fn existing(mut self, doc: &Value) -> Self {
        for kind in MEDIA_TYPES {
            let servers = serviceslot::servers_in(doc, serviceslot::section(kind));
            let left: Option<Vec<Slot>> = self.of(kind).map(|list| {
                list.iter()
                    .copied()
                    .filter(|t| exists(servers, *t))
                    .collect()
            });
            self.set(kind, left.filter(|list| !list.is_empty()));
        }
        self
    }

    /// These targets with the media types `sent` names replaced, or why
    /// they can't be: each needs a target, and each target has to exist in
    /// `doc`, the settings document. `null` goes back to the default.
    ///
    /// # Errors
    ///
    /// Says what is wrong with `sent`.
    fn changed(mut self, sent: &Value, doc: &Value) -> Result<Self, String> {
        let Some(sent) = sent.as_object() else {
            return Err(String::from("Request targets must be an object."));
        };
        for kind in MEDIA_TYPES {
            let list = match sent.get(kind) {
                None => continue,
                Some(Value::Null) => None,
                Some(Value::Array(list)) if !list.is_empty() => Some(list),
                Some(_) => {
                    return Err(String::from(
                        "Requests must go to at least one version of a title.",
                    ))
                }
            };
            let servers = serviceslot::servers_in(doc, serviceslot::section(kind));
            let targets = list
                .map(|list| {
                    list.iter()
                        .map(|value| {
                            target(value)
                                .filter(|slot| exists(servers, *slot))
                                .ok_or_else(|| {
                                    format!("Requests cannot go to {value}: it must be \"standard\" or the ID of a server with a version name.")
                                })
                        })
                        .collect::<Result<Vec<Slot>, String>>()
                })
                .transpose()?;
            self.set(kind, targets.map(in_order));
        }
        Ok(self)
    }

    /// Without this server; whether it was among them.
    fn forget(&mut self, media_type: &str, server_id: i64) -> bool {
        let gone = Slot::Service(server_id);
        let Some(list) = self.of(media_type).filter(|list| list.contains(&gone)) else {
            return false;
        };
        let left: Vec<Slot> = list.iter().copied().filter(|t| *t != gone).collect();
        self.set(media_type, Some(left).filter(|list| !list.is_empty()));
        true
    }
}

/// `main.defaultRequestTargets` of a settings document.
fn default_of(doc: &Value) -> Targets {
    doc.pointer("/main/defaultRequestTargets")
        .map(Targets::from_value)
        .unwrap_or_default()
}

/// The copies the requests of a user with these stored targets ask for,
/// the standard one first.
///
/// A server that no longer exists doesn't count, and whoever is left
/// without a target follows the default, as that falls back to standard.
#[must_use]
pub fn effective(settings: &Settings, stored: Option<&str>, media_type: &str) -> Vec<Slot> {
    let doc = settings.data();
    [Targets::stored(stored), default_of(doc)]
        .into_iter()
        .find_map(|targets| targets.existing(doc).of(media_type).map(<[Slot]>::to_vec))
        .unwrap_or_else(|| vec![Slot::Standard])
}

/// `effectiveRequestTargets`; `None` without a labelled server, where
/// everybody's requests go the same way.
#[must_use]
pub fn effective_json(settings: &Settings, stored: Option<&str>) -> Option<Value> {
    serviceslot::any_labelled(settings)
        .then(|| json_of(|kind| list_json(&effective(settings, stored, kind))))
}

/// `requestTargets` of a user's settings: their own choice. `None` when
/// there is nothing to say: no labelled server and no choice stored.
#[must_use]
pub fn own_json(settings: &Settings, stored: Option<&str>) -> Option<Value> {
    let own = Targets::stored(stored);
    (serviceslot::any_labelled(settings) || own != Targets::default())
        .then(|| own.existing(settings.data()).json())
}

/// The text to store for a user whose `requestTargets` are sent as `sent`.
///
/// # Errors
///
/// Says what is wrong with `sent`.
pub fn updated(
    settings: &Settings,
    stored: Option<&str>,
    sent: &Value,
) -> Result<Option<String>, String> {
    let doc = settings.data();
    Ok(Targets::stored(stored)
        .existing(doc)
        .changed(sent, doc)?
        .text())
}

/// Set `main.defaultRequestTargets` in a settings document to `sent`.
///
/// # Errors
///
/// Says what is wrong with `sent`.
pub fn set_default(doc: &mut Value, sent: &Value) -> Result<(), String> {
    let targets = default_of(doc).existing(doc).changed(sent, doc)?;
    store_default(doc, &targets);
    Ok(())
}

/// Unlike a user's, the default spells out the standard copy: nothing is
/// behind it.
fn store_default(doc: &mut Value, targets: &Targets) {
    if let Some(main) = doc.get_mut("main").and_then(Value::as_object_mut) {
        let json = json_of(|kind| list_json(targets.of(kind).unwrap_or(&[Slot::Standard])));
        main.insert(String::from("defaultRequestTargets"), json);
    }
}

/// Take a deleted server out of the default.
pub fn forget_default(doc: &mut Value, media_type: &str, server_id: i64) {
    let mut targets = default_of(doc);
    if targets.forget(media_type, server_id) {
        store_default(doc, &targets);
    }
}

/// Take a deleted server out of every user's targets.
///
/// # Errors
///
/// Fails on database errors.
pub async fn forget_server(tx: &mut Tx, media_type: &str, server_id: i64) -> Result<()> {
    let rows: Vec<Map<String, Value>> = tx
        .rows(
            r#"SELECT CAST("id" AS BIGINT) AS "id", "requestTargets" FROM "user" WHERE "requestTargets" IS NOT NULL"#,
            &[],
        )
        .await
        .context("reading the request targets")?;
    for row in &rows {
        let mut targets = Targets::stored(row.get("requestTargets").and_then(Value::as_str));
        let id = row.get("id").and_then(Value::as_i64);
        let (Some(id), true) = (id, targets.forget(media_type, server_id)) else {
            continue;
        };
        tx.execute(
            r#"UPDATE "user" SET "requestTargets" = ?1 WHERE "id" = ?2"#,
            &[Bind::OptText(targets.text()), Bind::Int(id)],
        )
        .await
        .context("saving the request targets")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    /// Radarr 1 and 2 and Sonarr 3 are labelled; 0 is the default server.
    fn settings(default: Option<Value>) -> Result<Settings> {
        let mut file = json!({
            "radarr": [
                {"id": 0, "isDefault": true}, {"id": 1, "buttonLabel": "Dub"},
                {"id": 2, "buttonLabel": "Kids"}, {"id": 4},
            ],
            "sonarr": [{"id": 0, "isDefault": true}, {"id": 3, "buttonLabel": "Dub"}],
        });
        if let Some(default) = default {
            crate::settings::merge(
                &mut file,
                json!({"main": {"defaultRequestTargets": default}}),
            );
        }
        Settings::from_file_value(file, None)
    }

    const S: Slot = Slot::Standard;

    #[test]
    fn a_user_follows_their_own_choice_then_the_default() -> Result<()> {
        let plain = settings(None)?;
        let of = |settings: &Settings, own: Option<&str>| {
            (
                effective(settings, own, "movie"),
                effective(settings, own, "tv"),
            )
        };
        assert_eq!(of(&plain, None), (vec![S], vec![S]), "standard at first");
        let default = settings(Some(json!({"movie": [1], "tv": ["standard", 3]})))?;
        let (dub, both) = (vec![Slot::Service(1)], vec![S, Slot::Service(3)]);
        assert_eq!(of(&default, None), (dub.clone(), both.clone()), "default");
        assert_eq!(
            of(&default, Some(r#"{"movie":[2,"standard"],"tv":null}"#)),
            (vec![S, Slot::Service(2)], both),
            "their own per type, the standard copy first"
        );
        // 4 has no name, 9 is gone and 3 is a Sonarr.
        for own in [r#"{"movie":[4,9,3],"tv":[1]}"#, r#"{"movie":[]}"#, "x"] {
            assert_eq!(of(&default, Some(own)).0, dub, "nothing left of {own}");
        }
        let stale = settings(Some(json!({"movie": [9], "tv": []})))?;
        assert_eq!(of(&stale, None), (vec![S], vec![S]), "nor of the default");
        Ok(())
    }

    #[test]
    fn answers_leave_targets_out_without_a_labelled_server() -> Result<()> {
        let plain = Settings::from_file_value(
            json!({"radarr": [{"id": 0, "isDefault": true}, {"id": 1}]}),
            None,
        )?;
        assert_eq!(effective_json(&plain, None), None, "no key");
        assert_eq!(own_json(&plain, None), None, "nothing stored");
        let stored = Some(r#"{"movie":["standard",1],"tv":null}"#);
        assert_eq!(
            own_json(&plain, stored),
            Some(json!({"movie": ["standard"], "tv": null})),
            "what is stored, as far as it exists"
        );
        let labelled = settings(None)?;
        assert_eq!(
            effective_json(&labelled, stored),
            Some(json!({"movie": ["standard", 1], "tv": ["standard"]})),
            "in effect"
        );
        assert_eq!(
            own_json(&labelled, None),
            Some(json!({"movie": null, "tv": null})),
            "the default"
        );
        Ok(())
    }

    #[test]
    fn only_existing_targets_are_saved() -> Result<()> {
        assert_eq!(target(&json!(1.0)), Some(Slot::Service(1)));
        assert_eq!(target(&json!(1.1)), None);
        assert_eq!(target(&json!(1e20)), None);
        let settings = settings(None)?;
        let save = |stored: Option<&str>, sent: Value| updated(&settings, stored, &sent);
        assert_eq!(
            save(None, json!({"movie": [2, "standard", 2, 1], "tv": null})),
            Ok(Some(String::from(
                r#"{"movie":["standard",1,2],"tv":null}"#
            ))),
            "in order, once each"
        );
        let stored = Some(r#"{"movie":[1],"tv":[3]}"#);
        assert_eq!(
            save(stored, json!({"tv": null})),
            Ok(Some(String::from(r#"{"movie":[1],"tv":null}"#))),
            "what isn't sent stays"
        );
        assert_eq!(
            save(stored, json!({"movie": null, "tv": null})),
            Ok(None),
            "nothing of their own"
        );
        for sent in [
            json!({"movie": []}),
            json!({"movie": "standard"}),
            json!({"movie": [0]}),
            json!({"movie": [4]}),
            json!({"movie": [3]}),
            json!({"tv": [1]}),
            json!({"movie": ["standard", 1.5]}),
            json!({"movie": ["dub"]}),
            json!({"movie": ["standard", null]}),
            json!(["standard"]),
            Value::Null,
        ] {
            assert!(save(stored, sent.clone()).is_err(), "{sent}");
        }
        Ok(())
    }

    #[test]
    fn the_default_is_replaced_not_merged() -> Result<()> {
        let mut doc = settings(None)?.data().clone();
        let stored = |doc: &Value| doc.pointer("/main/defaultRequestTargets").cloned();
        assert_eq!(stored(&doc), None, "absent until set");
        forget_default(&mut doc, "movie", 1);
        assert_eq!(stored(&doc), None, "and a deleted server adds nothing");
        assert_eq!(
            set_default(&mut doc, &json!({"movie": ["standard", 1]})),
            Ok(())
        );
        assert_eq!(
            stored(&doc),
            Some(json!({"movie": ["standard", 1], "tv": ["standard"]})),
            "the other type is standard"
        );
        assert_eq!(
            set_default(&mut doc, &json!({"movie": [2], "tv": [3]})),
            Ok(())
        );
        assert_eq!(
            stored(&doc),
            Some(json!({"movie": [2], "tv": [3]})),
            "a shorter list leaves nothing behind"
        );
        assert!(set_default(&mut doc, &json!({"movie": [9]})).is_err());
        forget_default(&mut doc, "movie", 3);
        assert_eq!(
            stored(&doc),
            Some(json!({"movie": [2], "tv": [3]})),
            "a Radarr's id is no Sonarr's"
        );
        forget_default(&mut doc, "tv", 3);
        assert_eq!(
            stored(&doc),
            Some(json!({"movie": [2], "tv": ["standard"]})),
            "back to standard"
        );
        Ok(())
    }

    /// The validator runs before the routes: it has to let their bodies
    /// through as they are.
    #[test]
    fn the_api_description_allows_targets() -> Result<()> {
        use crate::openapi::{Decision, Validator};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../seerr-api.yml");
        let validator = Validator::load(&path)?;
        let mut headers = axum::http::HeaderMap::new();
        for (name, value) in [("content-type", "application/json"), ("x-api-key", "key")] {
            headers.insert(name, axum::http::HeaderValue::from_static(value));
        }
        let decide = |uri: &'static str, body: &Value| {
            let bytes = body.to_string().into_bytes();
            let mut headers = headers.clone();
            headers.insert("content-length", bytes.len().into());
            let uri = axum::http::Uri::from_static(uri);
            validator.decide(&axum::http::Method::POST, &uri, &headers, Some(&bytes))
        };
        let user = |targets: Value| {
            (
                "/api/v1/user/3/settings/main",
                json!({"requestTargets": targets}),
            )
        };
        let main = |targets: Value| {
            (
                "/api/v1/settings/main",
                json!({"defaultRequestTargets": targets}),
            )
        };
        for (uri, body) in [
            user(json!({"movie": ["standard", 1], "tv": null})),
            user(json!({"movie": [0], "tv": ["standard"]})),
            main(json!({"movie": ["standard", 1], "tv": [2]})),
        ] {
            let verdict = decide(uri, &body);
            assert_eq!(verdict.unsure, None, "{body}");
            let Decision::Pass(validated) = verdict.decision else {
                anyhow::bail!("{body} is refused");
            };
            assert_eq!(validated.body.as_ref(), Some(&body), "unchanged");
        }
        for (uri, body) in [
            user(json!({"movie": []})),
            user(json!({"movie": ["dub"]})),
            main(json!({"tv": null})),
        ] {
            let refused = matches!(decide(uri, &body).decision, Decision::Reject(_));
            assert!(refused, "{body}");
        }
        Ok(())
    }
}
