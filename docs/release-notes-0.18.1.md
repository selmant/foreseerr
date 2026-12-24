---
title: Foreseerr v0.18.1 release notes
---

## One search for Discover and Library

- The header search now covers both pages. In **Library** it searches your
  Jellyfin titles; everywhere else, matching Library titles show above the
  Discover results, with a link to see them all in Library.
- A Library search with no match can continue in Discover with one click.
- The search term is kept in the URL, so Back and Forward work and Library
  filters survive changing the grid. Going back or clearing the search cancels
  a search that is still running.
- Library shows how many titles match. Series with no episodes no longer
  show **Play**.

## Sonarr 5

Sonarr 5 support now follows the pre-releases up to 5.0.0.3119 (it was
built against 5.0.0.2907).

- Multi-season packs import on their own. Sonarr 5.0.0.2941 and newer import
  every season of a pack grabbed by hand, so Foreseerr no longer makes you
  pick episodes for each file before **Import files** works. It still asks
  for the files Sonarr can't place, and for downloads from older builds that
  carry the "Multi-season download" warning.
- Release search shows how many aired episodes of a multi-season pack's
  seasons your library is still missing.
- A release that the indexer announces under a different TMDB title gets a
  warning that links to that title (Sonarr 5.0.0.3119 and newer; Radarr
  already reported this).
- Sonarr's `multipleSeries` rejection now gets a plain-language explanation
  instead of Sonarr's raw text.

## Fixes

- The selected language stays selected. Before, the app could switch back
  to English after a refresh or a language change (#82).
