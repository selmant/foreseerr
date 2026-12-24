---
title: Foreseerr v0.18.0 release notes
---

## Security

These fixes come from Seerr's latest security advisories. Update soon.

- Admin accounts are now protected from other user managers. Before, a user
  with **Manage Users** could remove Admin from another admin, change their
  settings or linked accounts, and then delete the demoted account. Now only
  the owner and that admin can change an admin's account, settings, linked
  accounts (Trakt, Simkl and AniList included) and push subscriptions.
  Nobody can change their own permissions from the user list.
- The image proxy only serves images while **Cache Images** is on. It refuses
  unusual paths, and it no longer stores the same image under many names, so
  crafted URLs can't churn the image cache.

## This week for you

- Discover has a new **This week for you** row with each viewer's latest
  weekly AI picks. Existing installs get it at the end of the Discover page;
  admins can move or hide it in Discover edit mode.
- Turning weekly picks off now hides last week's picks too, here and on the
  AI Picks page.

## Requests

- A pending request now completes when its title becomes available, instead
  of being approved and sent to Radarr or Sonarr again.
- An approved request whose Radarr or Sonarr server was deleted, with no
  default to fall back on, now fails and notifies. If the title is already
  available, the request completes instead. Before, it stayed approved
  forever.
- A request that completes on its way to Radarr or Sonarr is announced as
  available once, not twice.

## Plex

- Shows split across a 1080p and a 4K library stay available. Foreseerr now
  remembers every Plex item a title was seen in. The availability sync only
  forgets an item when Plex says it is gone, and treats any other Plex error
  as "still there".
- This adds a database migration (`AddMediaPlexRatingKeys`), the same one
  Seerr uses, so databases migrated by a current Seerr are still accepted.

## Other fixes

- Trakt apps created after 2026-10-01 have no Client Secret. They can now be
  saved and linked; the secret is optional everywhere.
- In the Foreseerr app, **Play** on a movie in **Ready to Watch** uses the
  app's player the first time instead of opening Jellyfin in the browser.
- Cards waiting off-screen no longer pulse. The animation made the Foreseerr
  app repaint about 60 times a second while idle, which made it lag and
  freeze.
- Movie and series pages refresh while a download runs, until the title is
  available. Before, they never refreshed.
- Request lists no longer refetch every row on load and on focus.
- Jellyfin servers that return other seasons' episodes in a season listing
  no longer confuse the scan.
- Studio and network pages on Discover use your language and region
  preferences.
- The DNS cache section of **Settings → Jobs & Cache** is hidden while the
  DNS cache is off. Turning the DNS cache or IPv4-first resolution on or off
  asks for a restart.
- Admins no longer get silent web pushes that only updated the app badge.
  Browsers penalize those.
- Email notifications stay readable in Gmail's dark mode.
- Updated translations from Seerr's Weblate.

## Upgrade notes

- Upgrades from earlier stable Foreseerr releases, including `v0.17.2`, are
  supported on SQLite and PostgreSQL. Back up your configuration and database
  before upgrading; downgrades are not supported.
- One new database migration (see Plex above).
- Images: `ghcr.io/selmant/foreseerr:v0.18.0` and
  `selmantr/foreseerr:v0.18.0`.
- Helm chart: `oci://ghcr.io/selmant/foreseerr/foreseerr-chart`, chart `0.18.0`,
  app `v0.18.0`.

## Compatibility

- The Seerr API is still fully supported, checked against Seerr's spec at
  `a60e1da63`. It has no breaking changes; responses changed only where
  Seerr's own did:
  - changes to an admin by someone other than the owner or that admin now
    get a 403;
  - `/imageproxy` answers 404 while image caching is off;
  - `dnsCache` is left out of the cache stats while the DNS cache is off;
  - media objects have a new `plexRatingKeys` field.
