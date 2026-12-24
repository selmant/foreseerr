---
title: Foreseerr v0.18.2 release notes
---

## Discover date filters

Choosing a date such as January 1 in **Discover → Movies** or **Discover → TV**
could cause a 500 error. Foreseerr now sends the date as `2026-01-01` instead
of `2026-1-1`. This fix covers both **From** and **To** in Discover and in
your Discover defaults ([#88](https://github.com/selmant/foreseerr/pull/88)).

If an existing saved default still causes an error, select the date again
and save your settings. For a bookmarked search, add the missing zeroes to
the date in the URL and update the bookmark.

## Maintenance

- Updated rustls to 0.23.48 in the server and 0.23.46 in the Shadow recorder
  ([#77](https://github.com/selmant/foreseerr/pull/77)).
- The new contributors list now credits only authors whose commits appear
  in the release notes ([#86](https://github.com/selmant/foreseerr/pull/86)).
