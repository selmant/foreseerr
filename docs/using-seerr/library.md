---
title: Library
description: Continue watching and browse titles already on your Jellyfin server.
sidebar_position: 2
---

# Library

Library is Foreseerr’s Watch Now surface. It is built for **Jellyfin-linked**
accounts. Plex and Emby keep Seerr-style availability and requests; they do not
get the same Library shelves or browse.

Open **Library** in the sidebar. Use **Overview** for shelves or **Browse** to
search and filter the catalog.

## Overview shelves

When your account is linked to Jellyfin, Overview can show:

- **Continue Watching** — in-progress movies and series
- **Recently Added** — movies and series ordered by the date Jellyfin added them.
  Linked accounts use the same date on Discover.
- **Recently Added Episodes** — the newest episode file per series, for up to
  16 series. Adding a whole season gives that show one spot.
- **Ready to Watch** — your requested titles available in Jellyfin

Use the shelf shortcuts to jump to Continue Watching, new titles, new episodes,
or your requests. **Search library** opens the full catalog; **Refresh** checks
for new additions and playback progress. Ready to Watch shows your requested
titles that Jellyfin can play, including series you have already started.

Shelf arrows work with touch and keyboard. Focus a shelf and use the left/right
arrow keys to browse it. Continue Watching cards show longer title names, a
clearly labeled resume action, and approximate time remaining when available.

The final card opens the complete catalog from Continue Watching, the catalog sorted by newest additions from Recently Added, and unwatched titles from Ready to Watch. The labels name these destinations. Recently Added Episodes stays a finite shelf because Browse lists movies and series, rather than individual episodes.

Empty shelves are omitted. If nothing is linked, Library tells you to link
Jellyfin in settings. Playback uses the normal Jellyfin link in a browser, or
the player of the [desktop app](native-desktop.md) when you use Foreseerr there.

Open a poster for series/season details, resume, next-unwatched, or rewatch
choices. Episode watched/unwatched toggles apply to Jellyfin (and to Trakt or
Simkl when those providers are enabled for the user).

Opening an episode card selects its season and keeps Play on that episode.
Opening a series prioritizes your paused episode, then the next one to watch.
The title panel shows playback progress for the selected episode. Choose a
season, search by episode name or number, or use **Hide watched** to focus on
what is left. Playback, **View Details**, and **Manage downloads** stay at the
bottom of the panel while you browse episodes. If Jellyfin cannot refresh the
title or season, use **Retry**; information already loaded stays visible.
Watch-status and rating actions keep their labels on phones.
The rating picker lets you choose any score from **1–10**, then **Save rating**.
**Cancel** closes the picker without changing your saved rating.
Open **Watch tracking** to see each service’s status and rating, refresh it,
or open tracking settings. See [Watch tracking](watch-tracking.md).

## Several versions of a title

When Jellyfin has more than one version of a movie or an episode, the play
button has a menu next to it. The button starts your default version, and the
menu lists all of them by name. You find it on the Overview shelves, in the
title panel and its episodes, in search results, and on the movie page and the
episodes of a series page. On a touch screen, open the poster first. A title
with one version has only the button.

Your default is **Version to Play First** under **User Settings → General**. It
is there once a server has a
[version name](/using-seerr/settings/services#version-name-optional); without
one, the button starts the version Jellyfin puts first. A version you have
started resumes first, also when it isn't your default. See
[Version to Play First](/using-seerr/users/editing-users#version-to-play-first).

While another version is half watched, Jellyfin's own page of a title selects
that one, also when you pick the main version from the menu in a browser. Change
it there under **Version**.

The watch button of a series page opens the series itself. Pick a version there
or in the list of episodes. Links in the calendar, the request list and issues
open the title without choosing a version.

## Browse

**Last Played** uses the most recent episode activity for each series so
movies and shows appear together in viewing order.

**Library → Browse** searches and filters the Jellyfin library: watch status
(unwatched, in progress, watched), genres, audio languages, and year range.
Results stay in Foreseerr so you can play, inspect, or manage a title without
leaving the app.
The [media management panel](media-management.md) provides release comparison
and manual import for mapped Radarr and Sonarr titles.

Titles load as you scroll, and **Load more titles** provides the same action
for keyboard navigation. It moves focus to the first newly loaded title. The
count below the grid shows how much of the catalog is loaded. If another page
fails, loaded titles remain usable and **Retry** resumes loading.

**Audio Languages** in the filter panel finds titles with a soundtrack in any of
the chosen languages, such as every film with a dub. A series counts as soon as
one episode has it. The languages come from the files' own labels, and the filter
needs Jellyfin 12 or later.

Watch status is available directly in the toolbar. Active genre, language, year,
and watch-status filters appear as removable chips. **Clear filters** keeps your
search and movie/series selection; the reset action on an empty result clears
both the search and filters. The filter panel updates results as you choose
and keeps **Show titles** visible while you scroll. Watch status, genres
and languages update immediately. Enter complete four-digit years, then choose **Apply year
range**, or use **Show results** to apply the range and close the panel. A
reversed range stays editable with an explanation. **Clear filters** also
clears any year range you are still typing.

## Skipped episode endings

Under **User Settings → General**, you can enable **Auto-complete skipped
episode endings**. When you have started a later episode, leftover paused
episodes at or above the minimum progress are marked watched in Jellyfin and
Trakt the next time Library loads. Simkl is not part of that cleanup.

This is off by default.

## Requests

Library does not request missing titles. Use [Discover](discover.md) for that.
The calendar still lists upcoming Radarr/Sonarr dates for titles you already
requested.

For long series, open **Request options → Watch Ahead** on the series detail
page to keep a buffer of unwatched episodes requested as you watch in Jellyfin.
You can also switch to **Watch Ahead** inside the TV request modal. Choose a
quick buffer of 5, 10, or 20 episodes, or enter any number from 1 to 50.
The dialog links to your default buffer in General settings. This is opt-in
per title and requires episode requests to be enabled.

Watch Ahead downloads each episode once. If a cleanup app such as Maintainerr
deletes a downloaded episode, Foreseerr doesn't request it again, and it
unmonitors the episode in Sonarr if the cleanup app left it monitored, so
Sonarr doesn't download it again. To get an episode back, monitor it in
Sonarr; Foreseerr leaves it alone after that.

Foreseerr remembers how far you got, so the buffer stays where it was when the
episodes you watched are deleted. To move it back, mark the episodes you
watched last as unwatched in Jellyfin while it still has them; playing one
again doesn't move it. To watch a show again whose files are gone, delete the
Watch Ahead request and make a new one.

In **Episodes**, choose a season and search by episode name or number. Select
the first episode, then **Add More Episodes** to choose the end of a range, or
**Include Future Episodes** to keep requesting new episodes from that point.
