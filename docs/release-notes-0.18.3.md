---
title: Foreseerr v0.18.3 release notes
---

This release fixes about 90 bugs, many of them new since the backend moved
to Rust in v0.15.0.

## Security

- **Windows only:** anyone who could reach a Foreseerr server running
  directly on Windows could read its files without signing in: the settings
  with the admin API key, the database, and files on other drives. This
  affects the Windows server archive of v0.15.0 to v0.18.2.
  With the Jellyfin plugin on Windows, a signed-in Jellyfin user could read
  files on other drives. Docker and Linux are not affected.

  If you use either on Windows, update now. If others could reach the server:

  1. Stop Foreseerr, delete `sessionSecret` from `settings.json`, and start
     it. This signs everyone out, including anyone with a copied session.
  2. Create a new API key in **Settings → General**.
  3. Change the passwords and keys of the services you connected.
  4. Ask users to change their password and link their accounts again.

- The address in `X-Forwarded-For` is only believed with **Enable Proxy
  Support** on. See the upgrade notes.

## Before you upgrade

- **Back up your configuration and database.** Downgrades are not supported.
  On PostgreSQL there is one new migration (`AdvanceUserIdSequence`).
- **Behind a reverse proxy, turn on Enable Proxy Support** in **Settings →
  Network** and restart. Without it, Foreseerr now sees the proxy's address
  instead of the visitor's. If you use Fail2ban, do this before you upgrade:
  otherwise it can ban the proxy, and with it everyone.
- **AI picks:** *Use my watch history* now also sends recently played Jellyfin
  titles and AniList titles to your AI provider, as the setting already said.
  Turn it off if you don't want that.
- **Every 48 or 72 hours:** jobs saved with these intervals ran every day.
  Choose the interval again and save to correct it.

## Requests

- Closing the page right after **Request** or **Approve** no longer leaves a
  request approved but never sent to Radarr or Sonarr.
- One slow server no longer blocks everyone's requests.
- A show that Sonarr can't look up gets a failed request you can retry. Before,
  the title and all its requests were deleted.
- Blocklisted titles stay blocklisted when an old request for them is
  approved, declined or deleted.
- Reporting an issue for a season or episode, and blocklisting a collection,
  work again.
- On SQLite, TV quotas count the requests of the first day of the period.

## Sonarr, Radarr and Watch Ahead

- On Sonarr 4, scans no longer decline Watch Ahead, ongoing and single-episode
  requests that have no downloads yet.
- Watch Ahead keeps its place when watched files are deleted, and doesn't
  start again from the first episode while Jellyfin is unreachable.
- Replacing a file with missing languages is finished later if a step fails.
- One offline server or library no longer stops the scan of the others.
- Titles are no longer marked as deleted when Jellyfin answers with an error.
- Editing **Limit Content Blocklisted per Tag** no longer empties the tag
  blocklist.

## Discover, library and calendar

- Title pages open when Rotten Tomatoes, the IMDb service or TVDB is down.
- Choosing several languages, or several genres in the library, shows titles
  with any of them.
- Filtered movie and series lists no longer end after 200 titles, except for
  filters that TMDB can't apply, such as external ratings.
- Date filters saved before v0.18.2 work without saving them again.
- Searches with spaces or special characters no longer fail.
- Radarr releases show on the right day in every time zone, and **4K Only**
  works.

## Linked accounts

- On PostgreSQL, linking Trakt and Tautulli watch data on profiles work.
- An interrupted Simkl download no longer empties your Simkl library.
- Marking a show with several seasons unwatched changes the right season on
  AniList.
- Signing out of one browser no longer signs out Jellyfin features and the
  paired player elsewhere. Anyone this already happened to has to sign out and
  sign in with Jellyfin once more.

## Notifications

- Long messages no longer get refused by Discord and Telegram, and titles
  without a description arrive in Slack.
- Emails have a message ID and show the time in the server's time zone.

## Server

- Foreseerr starts on an existing Overseerr configuration, without IPv6, with
  a host name in `HOST`, and with an empty or outdated `NODE_EXTRA_CA_CERTS`.
- A server's own self-signed certificate in `NODE_EXTRA_CA_CERTS` works again
  for web services such as Jellyfin and Radarr. For SMTP and PostgreSQL, see
  [Self-signed certificates](./using-seerr/advanced/self-signed-certificates.mdx).
- `NO_PROXY` entries such as `*.lan` work.
- Failed sign-ins are logged with the visitor's address again, so Fail2ban
  works. Behind a proxy this needs **Enable Proxy Support**.
- On Windows without Docker, set `HOST=0.0.0.0` if the server only answers on
  `localhost`.
- One old date in the database no longer breaks the user list.

## AI picks

- Providers that don't keep to the requested JSON format work.
- Hidden and blocklisted titles no longer use up picks.
- A slow Trakt, Jellyfin or AniList no longer fails the request.

## For API clients

- `GET /calendar`: Radarr entries are all-day, with dates as `YYYY-MM-DD`. The
  filters `is4k`, `includeEpisodes`, `serverId` and `includeUnmonitored` now
  work; the last two need an administrator and answer 403 otherwise.
- `/discover/movies` and `/discover/tv`: filtered lists that TMDB pages
  itself answer with `totalPages` and `totalResults` instead of `hasMore`.
- `/discover/trending`: `language` only filters by original language.
- `POST /request` without `is4k` counts as `is4k: false` when looking for
  duplicates.
- Creating or changing a Watch Ahead request answers 502 while Jellyfin can't
  be read.
- Unknown fields in request bodies are ignored again.

## Install

- Images: `ghcr.io/selmant/foreseerr:v0.18.3` and `selmantr/foreseerr:v0.18.3`.
- Helm chart: `oci://ghcr.io/selmant/foreseerr/foreseerr-chart`, chart `0.18.3`,
  app `v0.18.3`.
