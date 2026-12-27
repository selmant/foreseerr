---
title: Services
description: Configure your default services.
sidebar_position: 4
---

# Services

Radarr and Sonarr are configured on **Settings → Integrations**, below the
Trakt / AniList / MDBList / Simkl cards. There is no separate Services tab.

Queue warnings appear in [Interventions](../interventions.md). Upcoming dates
appear on the [Calendar](../calendar.md).

:::info
**If you keep separate copies of non-4K and 4K content in your media libraries, you will need to set up multiple Radarr/Sonarr instances and link each of them to Foreseerr.**

Foreseerr checks these linked servers to determine whether or not media has already been requested or is available, so two servers of each type are required _if you keep separate non-4K and 4K copies of media._

**If you only maintain one copy of media, you can instead simply set up one server and set the "Quality Profile" setting on a per-request basis.**
:::

### Keeping named copies separate

Give each version its own storage root. Different container paths can point to the same files. Foreseerr checks for shared files before deletion and blocks removal if a required server is unreachable. Restore connectivity and retry. With named versions configured, Foreseerr deletes individual files and keeps the title folder. It cannot lock imports made directly by Radarr or Sonarr, so avoid adopting files into another server during removal.

Removing a named server waits for active deliveries. When the API timeout is disabled, named deliveries use a 60-second timeout per Arr call. If a delivery times out, check the remote queue and library before retrying or retiring the server. The server may already have accepted the request.

### Radarr/Sonarr Settings

:::warning
**Only v3 & V4 Radarr/Sonarr servers are supported!** If your Radarr/Sonarr server is still running v2, you will need to upgrade in order to add it to Foreseerr.
::::

#### Default Server

At least one server needs to be marked as "Default" in order for requests to be sent successfully to Radarr/Sonarr.

If you have separate 4K Radarr/Sonarr servers, you need to designate default 4K servers _in addition to_ default non-4K servers.

#### 4K Server

Only select this option if you have separate non-4K and 4K servers. If you only have a single Radarr/Sonarr server, do _not_ check this box!

#### Server Name

Enter a friendly name for the Radarr/Sonarr server.

#### Hostname or IP Address

If you have Foreseerr installed on the same network as Radarr/Sonarr, you can set this to the local IP address of your Radarr/Sonarr server. Otherwise, this should be set to a valid hostname (e.g., `radarr.myawesomeserver.com`).

#### Port

This value should be set to the port that your Radarr/Sonarr server listens on. By default, Radarr uses port `7878` and Sonarr uses port `8989`, but you may need to set this to `443` or some other value if your Radarr/Sonarr server is hosted on a VPS or cloud provider.

#### Use SSL

Enable this setting to connect to Radarr/Sonarr via HTTPS rather than HTTP. Self-signed certificates are not trusted by default, but you can configure Foreseerr to accept them. See [Self-Signed Certificates](/using-seerr/advanced/self-signed-certificates) for details.

#### API Key

Enter your Radarr/Sonarr API key here. Do _not_ share these key publicly, as they can be used to gain administrator access to your Radarr/Sonarr servers!

You can locate the required API keys in Radarr/Sonarr in **Settings &rarr; General &rarr; Security**.

#### URL Base

If you have configured a URL base for your Radarr/Sonarr server, you _must_ enter it here in order for Foreseerr to connect to those services!

You can verify whether or not you have a URL base configured in your Radarr/Sonarr server at **Settings &rarr; General &rarr; Host**. (Note that a restart of your Radarr/Sonarr server is required if you modify this setting!)

#### Profiles, Root Folder, Minimum Availability

Select the default settings you would like to use for all new requests. Note that all of these options are required, and that requests will fail if any of these are not configured!

#### Enable Instant Requests

When enabled, the request button submits using the server's configured defaults. When disabled, users can choose the profile, root folder, quality options, and seasons in the request window.

#### External URL (optional)

If the hostname or IP address you configured above is not accessible outside your network, you can set a different URL here. This "external" URL is used to add clickable links to your Radarr/Sonarr servers on media detail pages.

#### Enable Scan (optional)

Enable this setting if you would like to scan your Radarr/Sonarr server for existing media/request status. It is recommended that you enable this setting, so that users cannot submit requests for media which has already been requested or is already available.

#### Enable Automatic Search (optional)

Enable this setting to have Radarr/Sonarr automatically search for media upon approval of a request.

#### Required Audio and Subtitle Languages (Sonarr, optional)

Languages an imported episode's tracks must include: at least one from each
list, with separate lists for anime. A file without one shows up in
[Interventions](/using-seerr/interventions#required-languages) to replace or
keep. The check needs **Enable Scan**. Only subtitles inside the file count.

#### Version Name (optional)

A name, such as `Dub`, marks the server as the home of a separate version of
your library. Use it when one Radarr/Sonarr instance keeps a second copy, for
example a dubbed one next to the original:

- There is still one **Request** button. You decide for each user which versions
  it asks for: the standard one, the ones on named servers, or several at once.
  See [Send Requests To](/using-seerr/users/editing-users#send-requests-to) for
  one user and [the default](/using-seerr/settings/users#send-requests-to) for
  everybody else. Until you change it, all requests go to the standard version.
- The version has its own status badge, download progress, and **Remove from
  Dub** action under **Manage**. None of them change the standard version.
- With a named server configured, removing a standard or 4K copy keeps its
  folder even if the named server has yet to import the title. Removal stops
  if a required server cannot confirm which files it manages.
- Named servers accept whole seasons only. Users need the Standard target to
  request individual episodes or use Watch Ahead. Both options are hidden
  for users assigned only named versions.

A server with a version name:

- needs its own Radarr/Sonarr instance. Foreseerr refuses a second entry for an
  instance it already has, because removing one copy would delete the other.
- needs a name of its own. Another Radarr (or another Sonarr) can't have it
  too, and `Standard` is taken by the normal version.
- needs **Enable Scan**, which is where its status comes from.
- cannot be a **Default Server** or a **4K Server**.

A named server keeps its hostname, port, SSL setting and URL base. To use
a different instance, remove the entry and add the replacement separately.
You can still rotate the API key on the same instance.

The name can only be set while adding the server. Later you can change it, but
not remove it or give one to an existing server; delete the entry and add it
again instead. Deleting a server with a version name declines its open requests
and takes it out of every user's setting. A user left without a version follows
the default again.

##### Named versions in your Jellyfin library

Jellyfin can show both copies as one title with two versions. Foreseerr can scan
such a library: a file whose version label is the version name of a server
belongs to that server, and never makes the standard version available. If the
named version is all there is of a movie, season, or episode, the standard one
can still be requested. A title with any other version counts as usual.

Foreseerr reads the label from the file name, so name the files the way Jellyfin
documents it. With the version name `Dub`:

| | File |
| --- | --- |
| Movie | `Movie (2020)/Movie (2020) - Dub.mkv` |
| Episode | `Show/Season 01/Show - S01E01 - Dub.mkv` or `Show - S01E01 - Title - Dub.mkv` |

- A movie file has to start with the exact name of its folder.
- The label has to be the whole version name. Upper and lower case and extra
  spaces don't matter. `Dub 1080p` is another label.
- Movies are compared with the Radarr names and series with the Sonarr names.
- When a title has several versions, each user can choose
  [which one plays first](/using-seerr/users/editing-users#version-to-play-first).
- When you change the version name, rename the files too. Until then they count
  as the standard version.
- Titles that an earlier scan already marked as available because of a named
  version are corrected by the **Media Availability Sync** job, unless your
  default Radarr/Sonarr has them. A season with only some episodes in another
  version becomes partially available. Sync checks previously stored Jellyfin IDs even if you have disabled their
  libraries. It searches only enabled libraries for additional matches.

:::warning
If this server's files are in a library of their own and don't carry the label,
leave that library disabled in Foreseerr. The same goes for Plex, where
Foreseerr can't tell the versions apart. Otherwise the library scan counts those
files as the standard version.
:::

:::warning
Back up your database and `settings.json` before upgrading to the version that
adds this setting. The upgrade changes the database, and version 0.18.2 and
older refuse to start on it. To go back, restore the backup.
:::

## Intervention cleanup

On the same Integrations page, **Intervention cleanup** can automatically
reject overdue Arr queue warnings after a grace period. See
[Interventions](../interventions.md).
