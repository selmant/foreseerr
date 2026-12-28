---
title: Editing Users
description: Edit user settings and permissions.
sidebar_position: 3
---

# Editing Users

From the **User List**, you can click the **Edit** button to modify a particular user's settings.

You can also click the check boxes and click the **Bulk Edit** button to set user permissions for multiple users at once.

## General

### Display Name

You can optionally set a "friendly name" for any user. This name will be used in lieu of their media server (Jellyfin/Emby/Plex) username (for users imported from the media server) or their email address (for manually-created local users).

### Email

:::note
This field is read-only for users imported from Plex.
:::
You can optionally set a proper email address for any user. This email address will be used for notifications, local sign-in and password resets.

By default, users imported from Jellyfin/Emby will use their media server username as their email address.

:::warning
You cannot leave this field blank.
:::

### Display Language

Users can override the [global display language](/using-seerr/settings/general#display-language) to use Foreseerr in their preferred language.

### Discover Region & Discover Language

Users can override the [global filter settings](/using-seerr/settings/general#discover-region-discover-language--streaming-region) to suit their own preferences.

### Send Requests To

Shown to users with the **Manage Users** permission once a Radarr or Sonarr server has a [version name](/using-seerr/settings/services#version-name-optional), separately for movies and series. Users cannot see or change it for themselves.

Check **Override Default** and select the versions this user's requests are for. Without an override, the user follows [the default](/using-seerr/settings/users#send-requests-to). For example, with a server named `Dub`:

| Selected         | The user's Request button                                           |
| ---------------- | ------------------------------------------------------------------- |
| Standard         | Works as without the server                                         |
| Dub              | Asks for the dub only, and shows its status as the title's own      |
| Standard and Dub | Asks for both, or for the one that is missing if the other is there |

For a user with several versions, one press of the button:

- counts once against the request limits.
- is one entry in the request list. Approving, declining or editing it covers all of its versions, except that the server, quality profile and similar options are those of one version. Retrying and deleting are done per version.

A user without the standard version can request whole seasons, but not single episodes or Watch Ahead.

These versions are also used for automatic requests from watchlists and for requests made on the user's behalf, unless a server is chosen in the request window. 4K requests are not affected.

### Movie Request Limit & Series Request Limit

You can override the default settings and assign different request limits for specific users by checking the **Enable Override** box and selecting the desired request limit and time period.

Unless an override is configured, users are granted the global request limits.

Note that users with the **Manage Users** permission are exempt from request limits, since that permission also grants the ability to submit requests on behalf of other users.

Users are also unable to modify their own request limits.

### Version to Play First

Shown once a Radarr or Sonarr server has a [version name](/using-seerr/settings/services#version-name-optional), when your media server is Jellyfin. Users can change it for themselves, and users with the **Manage Users** permission for others.

A movie or episode can have several versions in the library, for example a standard one and one named `Dub`. This setting decides which one the play button starts:

| Selected                    | The play button starts                               |
| --------------------------- | ---------------------------------------------------- |
| As the library orders them  | The version Jellyfin puts first                      |
| Standard                    | The first version that belongs to no named server    |
| A version name, such as Dub | The version of the Radarr or Sonarr server so called |

- The menu next to the play button has every version, whatever is selected here.
- A title without the selected version plays the one Jellyfin puts first.
- A version you have started but not finished comes first until you finish it, so that it resumes.
- The preference follows a rename or resets on deletion only when the last server using that name changes. If Radarr and Sonarr share a name and you rename only Radarr, the preference keeps the old name for series. Movies without that name use library order.

See [Several versions of a title](/using-seerr/library#several-versions-of-a-title).

:::warning
Back up your database before upgrading to the version that adds this setting. The upgrade changes the database, and older versions refuse to start on it. To go back, restore the backup.
:::

## Password

All "local users" are assigned passwords upon creation, but users imported from Plex can also optionally configure passwords to enable sign-in using their email address.

Passwords must be a minimum of 8 characters long.

## Notifications

Users can configure their personal notification settings here. Please see [Notifications](/using-seerr/notifications/) for details on configuring and enabling notifications.

## Permissions

Users cannot modify their own permissions. Users with the **Manage Users** permission can manage permissions of other users, except those of users with the **Admin** permission.

## Linked Accounts

Trakt, AniList, and Simkl are linked from the user's own profile (**Settings →
Linked Accounts**), not from this admin edit form. An admin must configure the
apps first under [Integrations](/using-seerr/settings/integrations). MDBList
uses a single instance API key and is not linked per user.

Available services appear as connection cards with direct **Link** buttons.
Connected cards link to the user's library or lists. **Unlink** disconnects a
service from Foreseerr; it does not delete the external account.

For Trakt and Simkl, **Copy code** copies the authorization code and **Open
Trakt** or **Open Simkl** opens the provider in a new tab. Keep the dialog open;
it updates automatically after authorization. The countdown shows how long the
code remains valid, and an expired code can be replaced without closing the
dialog. For AniList, open the authorization page, then return and paste its PIN
before choosing **Link AniList**.

Jellyfin supports a username and password or **Quick Connect**. Quick Connect
shows a copyable code to enter in your Jellyfin app. **Use Password Instead**
switches back to sign-in; **Cancel** closes the dialog and stops waiting for
authorization.

**Watch trackers** (below the identity cards) control whether watched status and
ratings fan out to Trakt, AniList, or Simkl. They default to **on** after the
account is linked. Turning a tracker off does not unlink it. AniList is marked
Experimental because season/episode mapping is not always 1:1 with TMDB.
Use the **Watch Trackers** shortcut at the top to jump to these controls.

## Skipped episode endings

On the user's **General** settings, **Auto-complete skipped episode endings**
marks leftover paused episodes watched in Jellyfin and Trakt when a later
episode has already been started. See [Library](/using-seerr/library#skipped-episode-endings).
