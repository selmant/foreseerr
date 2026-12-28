---
title: Foreseerr v0.19.0 release notes
---

**Back up your database and configuration before upgrading.** This release migrates the database on startup. Older versions refuse to open the upgraded database. To roll back, restore the matching pre-upgrade database and configuration before starting the older version.

## Request multiple versions

You can now request the standard version and a dubbed copy together. Foreseerr sends each missing version to its own Radarr or Sonarr server. The requests share one approval and count once toward quota. Foreseerr tracks availability separately for each version.

Existing users keep requesting Standard by default. To add a version:

1. Add a secondary Radarr or Sonarr server with a separate storage root. Leave Default and 4K off, turn on **Enable Scan**, and set **Version Name** (for example, `Dub`).
2. Choose **Send Requests To** in the default user settings or for an individual user.
3. Select the versions that user should receive. Keep Standard enabled for Watch Ahead and individual episodes. Named Sonarr servers accept whole seasons only.

See [service settings](./using-seerr/settings/services.md) for Jellyfin file naming and shared library setup.

## Choose a Jellyfin version to play

Once you give a Radarr or Sonarr server a version name, Jellyfin users can choose a default under **User Settings → General → Version to Play First**. To pick a different version for one movie or episode, use the menu next to **Play**. If you’ve already started watching a version, it takes priority when you resume.

You can now open **Player Settings** from the desktop sidebar or the **More** menu.

## Fixes and support

- Sonarr scans now keep approved requests for monitored shows when Sonarr has no seasons listed yet ([#112](https://github.com/selmant/foreseerr/issues/112)). If a previous scan already declined your request, submit it again after upgrading.
- Language checks for named versions preserve Watch Ahead for the original version. Removing a server and adding another no longer reuses its request identity.
- Find **Report a Bug** and the [Foreseerr Discord](https://discord.gg/rtdrm3kj9q) in **About**.

## Install

- GitHub Container Registry: `ghcr.io/selmant/foreseerr:v0.19.0`
- Docker Hub: `selmantr/foreseerr:v0.19.0`
- Helm: `oci://ghcr.io/selmant/foreseerr/foreseerr-chart` with `--version 0.19.0`
