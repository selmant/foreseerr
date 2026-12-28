//! The postgres migrations, in the order `TypeORM` runs them, with the
//! statements each `up()` sends.
//!
//! Generated from Node's `server/migration/postgres` by the former
//! `scripts/gen-migrations.ts`; maintained by hand since the Node server
//! was removed. A new migration is appended with a later timestamp and a
//! `TypeORM`-style class name, never edited once released.

use super::Migration;

/// `CREATE TABLE "migrations"` as `TypeORM` writes it.
pub(super) const MIGRATIONS_TABLE: &str = "CREATE TABLE \"migrations\" (\"id\" SERIAL NOT NULL, \"timestamp\" bigint NOT NULL, \"name\" character varying NOT NULL, CONSTRAINT \"PK_8c82d7f526340ab734260ea46be\" PRIMARY KEY (\"id\"))";

/// Move the `user` id sequence past the stored ids.
///
/// An insert that names its id leaves the sequence behind, and the next one
/// without an id then takes an id in use. The sequence never moves back, so
/// the ids of removed users stay unused.
pub const ADVANCE_USER_IDS: &str = r#"SELECT setval(s.seq, m.id)
FROM (SELECT CAST(pg_get_serial_sequence('"user"', 'id') AS regclass) AS seq) s,
     (SELECT MAX("id") AS id FROM "user") m
WHERE m.id >= COALESCE(pg_sequence_last_value(s.seq), 0)"#;

/// Every migration, oldest first.
pub(super) const MIGRATIONS: &[Migration] = &[
    Migration {
        timestamp: 1_734_786_061_496,
        name: "InitialMigration1734786061496",
        queries: &[
            "CREATE TABLE \"blacklist\" (\"id\" SERIAL NOT NULL, \"mediaType\" character varying NOT NULL, \"title\" character varying, \"tmdbId\" integer NOT NULL, \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"userId\" integer, \"mediaId\" integer, CONSTRAINT \"UQ_6bbafa28411e6046421991ea21c\" UNIQUE (\"tmdbId\"), CONSTRAINT \"REL_62b7ade94540f9f8d8bede54b9\" UNIQUE (\"mediaId\"), CONSTRAINT \"PK_04dc42a96bf0914cda31b579702\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_6bbafa28411e6046421991ea21\" ON \"blacklist\" (\"tmdbId\") ",
            "CREATE TABLE \"season_request\" (\"id\" SERIAL NOT NULL, \"seasonNumber\" integer NOT NULL, \"status\" integer NOT NULL DEFAULT '1', \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), \"requestId\" integer, CONSTRAINT \"PK_4811e502081543bf620f1fa4328\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"media_request\" (\"id\" SERIAL NOT NULL, \"status\" integer NOT NULL, \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), \"type\" character varying NOT NULL, \"is4k\" boolean NOT NULL DEFAULT false, \"serverId\" integer, \"profileId\" integer, \"rootFolder\" character varying, \"languageProfileId\" integer, \"tags\" text, \"isAutoRequest\" boolean NOT NULL DEFAULT false, \"mediaId\" integer NOT NULL, \"requestedById\" integer, \"modifiedById\" integer, CONSTRAINT \"PK_f8334500e8e12db87536558c66c\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"season\" (\"id\" SERIAL NOT NULL, \"seasonNumber\" integer NOT NULL, \"status\" integer NOT NULL DEFAULT '1', \"status4k\" integer NOT NULL DEFAULT '1', \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), \"mediaId\" integer NOT NULL, CONSTRAINT \"PK_8ac0d081dbdb7ab02d166bcda9f\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"media\" (\"id\" SERIAL NOT NULL, \"mediaType\" character varying NOT NULL, \"tmdbId\" integer NOT NULL, \"tvdbId\" integer, \"imdbId\" character varying, \"status\" integer NOT NULL DEFAULT '1', \"status4k\" integer NOT NULL DEFAULT '1', \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), \"lastSeasonChange\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"mediaAddedAt\" TIMESTAMP WITH TIME ZONE DEFAULT now(), \"serviceId\" integer, \"serviceId4k\" integer, \"externalServiceId\" integer, \"externalServiceId4k\" integer, \"externalServiceSlug\" character varying, \"externalServiceSlug4k\" character varying, \"ratingKey\" character varying, \"ratingKey4k\" character varying, \"jellyfinMediaId\" character varying, \"jellyfinMediaId4k\" character varying, CONSTRAINT \"UQ_41a289eb1fa489c1bc6f38d9c3c\" UNIQUE (\"tvdbId\"), CONSTRAINT \"PK_f4e0fcac36e050de337b670d8bd\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_7157aad07c73f6a6ae3bbd5ef5\" ON \"media\" (\"tmdbId\") ",
            "CREATE INDEX \"IDX_41a289eb1fa489c1bc6f38d9c3\" ON \"media\" (\"tvdbId\") ",
            "CREATE INDEX \"IDX_7ff2d11f6a83cb52386eaebe74\" ON \"media\" (\"imdbId\") ",
            "CREATE TABLE \"watchlist\" (\"id\" SERIAL NOT NULL, \"ratingKey\" character varying NOT NULL, \"mediaType\" character varying NOT NULL, \"title\" character varying NOT NULL, \"tmdbId\" integer NOT NULL, \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), \"requestedById\" integer, \"mediaId\" integer NOT NULL, CONSTRAINT \"UNIQUE_USER_DB\" UNIQUE (\"tmdbId\", \"requestedById\"), CONSTRAINT \"PK_0c8c0dbcc8d379117138e71ad5b\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_939f205946256cc0d2a1ac51a8\" ON \"watchlist\" (\"tmdbId\") ",
            "CREATE TABLE \"user_push_subscription\" (\"id\" SERIAL NOT NULL, \"endpoint\" character varying NOT NULL, \"p256dh\" character varying NOT NULL, \"auth\" character varying NOT NULL, \"userId\" integer, CONSTRAINT \"UQ_f90ab5a4ed54905a4bb51a7148b\" UNIQUE (\"auth\"), CONSTRAINT \"PK_397020e7be9a4086cc798e0bb63\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"user_settings\" (\"id\" SERIAL NOT NULL, \"locale\" character varying NOT NULL DEFAULT '', \"discoverRegion\" character varying, \"streamingRegion\" character varying, \"originalLanguage\" character varying, \"pgpKey\" character varying, \"discordId\" character varying, \"pushbulletAccessToken\" character varying, \"pushoverApplicationToken\" character varying, \"pushoverUserKey\" character varying, \"pushoverSound\" character varying, \"telegramChatId\" character varying, \"telegramSendSilently\" boolean, \"watchlistSyncMovies\" boolean, \"watchlistSyncTv\" boolean, \"notificationTypes\" text, \"userId\" integer, CONSTRAINT \"REL_986a2b6d3c05eb4091bb8066f7\" UNIQUE (\"userId\"), CONSTRAINT \"PK_00f004f5922a0744d174530d639\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"user\" (\"id\" SERIAL NOT NULL, \"email\" character varying NOT NULL, \"plexUsername\" character varying, \"jellyfinUsername\" character varying, \"username\" character varying, \"password\" character varying, \"resetPasswordGuid\" character varying, \"recoveryLinkExpirationDate\" date, \"userType\" integer NOT NULL DEFAULT '1', \"plexId\" integer, \"jellyfinUserId\" character varying, \"jellyfinDeviceId\" character varying, \"jellyfinAuthToken\" character varying, \"plexToken\" character varying, \"permissions\" integer NOT NULL DEFAULT '0', \"avatar\" character varying NOT NULL, \"movieQuotaLimit\" integer, \"movieQuotaDays\" integer, \"tvQuotaLimit\" integer, \"tvQuotaDays\" integer, \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), CONSTRAINT \"UQ_e12875dfb3b1d92d7d7c5377e22\" UNIQUE (\"email\"), CONSTRAINT \"PK_cace4a159ff9f2512dd42373760\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"issue_comment\" (\"id\" SERIAL NOT NULL, \"message\" text NOT NULL, \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), \"userId\" integer, \"issueId\" integer, CONSTRAINT \"PK_2ad05784e2ae661fa409e5e0248\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"issue\" (\"id\" SERIAL NOT NULL, \"issueType\" integer NOT NULL, \"status\" integer NOT NULL DEFAULT '1', \"problemSeason\" integer NOT NULL DEFAULT '0', \"problemEpisode\" integer NOT NULL DEFAULT '0', \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), \"mediaId\" integer, \"createdById\" integer, \"modifiedById\" integer, CONSTRAINT \"PK_f80e086c249b9f3f3ff2fd321b7\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"discover_slider\" (\"id\" SERIAL NOT NULL, \"type\" integer NOT NULL, \"order\" integer NOT NULL, \"isBuiltIn\" boolean NOT NULL DEFAULT false, \"enabled\" boolean NOT NULL DEFAULT true, \"title\" character varying, \"data\" character varying, \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), CONSTRAINT \"PK_20a71a098d04bae448e4d51db23\" PRIMARY KEY (\"id\"))",
            "CREATE TABLE \"session\" (\"expiredAt\" bigint NOT NULL, \"id\" character varying(255) NOT NULL, \"json\" text NOT NULL, CONSTRAINT \"PK_f55da76ac1c3ac420f444d2ff11\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_28c5d1d16da7908c97c9bc2f74\" ON \"session\" (\"expiredAt\") ",
            "ALTER TABLE \"blacklist\" ADD CONSTRAINT \"FK_53c1ab62c3e5875bc3ac474823e\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE NO ACTION ON UPDATE NO ACTION",
            "ALTER TABLE \"blacklist\" ADD CONSTRAINT \"FK_62b7ade94540f9f8d8bede54b99\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"season_request\" ADD CONSTRAINT \"FK_6f14737e346d6b27d8e50d2157a\" FOREIGN KEY (\"requestId\") REFERENCES \"media_request\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"media_request\" ADD CONSTRAINT \"FK_a1aa713f41c99e9d10c48da75a0\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"media_request\" ADD CONSTRAINT \"FK_6997bee94720f1ecb7f31137095\" FOREIGN KEY (\"requestedById\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"media_request\" ADD CONSTRAINT \"FK_f4fc4efa14c3ba2b29c4525fa15\" FOREIGN KEY (\"modifiedById\") REFERENCES \"user\"(\"id\") ON DELETE SET NULL ON UPDATE NO ACTION",
            "ALTER TABLE \"season\" ADD CONSTRAINT \"FK_087099b39600be695591da9a49c\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"watchlist\" ADD CONSTRAINT \"FK_ae34e6b153a90672eb9dc4857d7\" FOREIGN KEY (\"requestedById\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"watchlist\" ADD CONSTRAINT \"FK_6641da8d831b93dfcb429f8b8bc\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"user_push_subscription\" ADD CONSTRAINT \"FK_03f7958328e311761b0de675fbe\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"user_settings\" ADD CONSTRAINT \"FK_986a2b6d3c05eb4091bb8066f78\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"issue_comment\" ADD CONSTRAINT \"FK_707b033c2d0653f75213614789d\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"issue_comment\" ADD CONSTRAINT \"FK_180710fead1c94ca499c57a7d42\" FOREIGN KEY (\"issueId\") REFERENCES \"issue\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"issue\" ADD CONSTRAINT \"FK_276e20d053f3cff1645803c95d8\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"issue\" ADD CONSTRAINT \"FK_10b17b49d1ee77e7184216001e0\" FOREIGN KEY (\"createdById\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"issue\" ADD CONSTRAINT \"FK_da88a1019c850d1a7b143ca02e5\" FOREIGN KEY (\"modifiedById\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
        ],
    },
    Migration {
        timestamp: 1_734_786_596_045,
        name: "AddTelegramMessageThreadId1734786596045",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"telegramMessageThreadId\" character varying",
        ],
    },
    Migration {
        timestamp: 1_734_805_738_349,
        name: "AddOverrideRules1734805738349",
        queries: &[
            "CREATE TABLE \"override_rule\" (\"id\" SERIAL NOT NULL, \"radarrServiceId\" integer, \"sonarrServiceId\" integer, \"users\" character varying, \"genre\" character varying, \"language\" character varying, \"keywords\" character varying, \"profileId\" integer, \"rootFolder\" character varying, \"tags\" character varying, \"createdAt\" TIMESTAMP NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP NOT NULL DEFAULT now(), CONSTRAINT \"PK_657f810c7b20a4fce45aee8f182\" PRIMARY KEY (\"id\"))",
        ],
    },
    Migration {
        timestamp: 1_734_809_898_562,
        name: "FixNullFields1734809898562",
        queries: &[
            "ALTER TABLE \"watchlist\" DROP CONSTRAINT \"FK_6641da8d831b93dfcb429f8b8bc\"",
            "ALTER TABLE \"watchlist\" ALTER COLUMN \"mediaId\" DROP NOT NULL",
            "ALTER TABLE \"media_request\" DROP CONSTRAINT \"FK_a1aa713f41c99e9d10c48da75a0\"",
            "ALTER TABLE \"media_request\" ALTER COLUMN \"mediaId\" DROP NOT NULL",
            "ALTER TABLE \"season\" DROP CONSTRAINT \"FK_087099b39600be695591da9a49c\"",
            "ALTER TABLE \"season\" ALTER COLUMN \"mediaId\" DROP NOT NULL",
            "ALTER TABLE \"watchlist\" ADD CONSTRAINT \"FK_6641da8d831b93dfcb429f8b8bc\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"media_request\" ADD CONSTRAINT \"FK_a1aa713f41c99e9d10c48da75a0\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE \"season\" ADD CONSTRAINT \"FK_087099b39600be695591da9a49c\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
        ],
    },
    Migration {
        timestamp: 1_737_320_080_282,
        name: "AddBlacklistTagsColumn1737320080282",
        queries: &[
            "ALTER TABLE \"blacklist\" ADD blacklistedTags character varying",
        ],
    },
    Migration {
        timestamp: 1_743_023_615_532,
        name: "UpdateWebPush1743023615532",
        queries: &[
            "ALTER TABLE \"user_push_subscription\" ADD \"userAgent\" character varying",
            "ALTER TABLE \"user_push_subscription\" ADD \"createdAt\" TIMESTAMP DEFAULT now()",
            "ALTER TABLE \"user_push_subscription\" DROP CONSTRAINT \"UQ_f90ab5a4ed54905a4bb51a7148b\"",
        ],
    },
    Migration {
        timestamp: 1_743_107_707_465,
        name: "AddUserAvatarCacheFields1743107707465",
        queries: &[
            "ALTER TABLE \"user\" ADD \"avatarETag\" character varying",
            "ALTER TABLE \"user\" ADD \"avatarVersion\" character varying",
        ],
    },
    Migration {
        timestamp: 1_745_492_376_568,
        name: "UpdateWebPush1745492376568",
        queries: &[
            "ALTER TABLE \"blacklist\" RENAME COLUMN \"blacklistedtags\" TO \"blacklistedTags\"",
        ],
    },
    Migration {
        timestamp: 1_746_811_308_203,
        name: "FixIssueTimestamps1746811308203",
        queries: &[
            "
        ALTER TABLE \"watchlist\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"watchlist\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"override_rule\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"override_rule\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"season_request\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"season_request\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"media_request\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"media_request\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"user_push_subscription\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"user\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"user\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"blacklist\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"season\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"season\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"media\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"media\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"issue\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"issue\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"issue_comment\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"issue_comment\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"discover_slider\"
        ALTER COLUMN \"createdAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"createdAt\" AT TIME ZONE 'UTC'
      ",
            "
        ALTER TABLE \"discover_slider\"
        ALTER COLUMN \"updatedAt\" TYPE TIMESTAMP WITH TIME ZONE
        USING \"updatedAt\" AT TIME ZONE 'UTC'
      ",
        ],
    },
    Migration {
        timestamp: 1_765_233_385_034,
        name: "AddUniqueConstraintToPushSubscription1765233385034",
        queries: &[
            "
      DELETE FROM \"user_push_subscription\"
      WHERE id NOT IN (
        SELECT MAX(id)
        FROM \"user_push_subscription\"
        GROUP BY \"endpoint\", \"userId\"
      )
    ",
            "ALTER TABLE \"user_push_subscription\" ADD CONSTRAINT \"UQ_6427d07d9a171a3a1ab87480005\" UNIQUE (\"endpoint\", \"userId\")",
        ],
    },
    Migration {
        timestamp: 1_770_627_987_304,
        name: "AddPerformanceIndexes1770627987304",
        queries: &[
            "CREATE INDEX \"IDX_4c696e8ed36ae34fe18abe59d2\" ON \"media_request\" (\"status\") ",
            "CREATE INDEX \"IDX_c730c2d67f271a372c39a07b7e\" ON \"media\" (\"status\") ",
            "CREATE INDEX \"IDX_5d6218de4f547909391a5c1347\" ON \"media\" (\"status4k\") ",
            "CREATE INDEX \"IDX_f8233358694d1677a67899b90a\" ON \"media\" (\"tmdbId\", \"mediaType\") ",
        ],
    },
    Migration {
        timestamp: 1_771_080_196_816,
        name: "RenameBlacklistToBlocklist1771080196816",
        queries: &[
            "ALTER TABLE \"blacklist\" RENAME TO \"blocklist\"",
            "ALTER TABLE \"blocklist\" RENAME COLUMN \"blacklistedTags\" TO \"blocklistedTags\"",
        ],
    },
    Migration {
        timestamp: 1_771_259_406_751,
        name: "AddForeignKeyIndexes1771259406751",
        queries: &[
            "ALTER TABLE \"blocklist\" DROP CONSTRAINT \"FK_53c1ab62c3e5875bc3ac474823e\"",
            "ALTER TABLE \"blocklist\" DROP CONSTRAINT \"FK_62b7ade94540f9f8d8bede54b99\"",
            "DROP INDEX \"public\".\"IDX_6bbafa28411e6046421991ea21\"",
            "CREATE SEQUENCE IF NOT EXISTS \"blocklist_id_seq\" OWNED BY \"blocklist\".\"id\"",
            "ALTER TABLE \"blocklist\" ALTER COLUMN \"id\" SET DEFAULT nextval('\"blocklist_id_seq\"')",
            "ALTER TABLE \"blocklist\" ALTER COLUMN \"id\" DROP DEFAULT",
            "CREATE INDEX \"IDX_ae34e6b153a90672eb9dc4857d\" ON \"watchlist\" (\"requestedById\") ",
            "CREATE INDEX \"IDX_6641da8d831b93dfcb429f8b8b\" ON \"watchlist\" (\"mediaId\") ",
            "CREATE INDEX \"IDX_707b033c2d0653f75213614789\" ON \"issue_comment\" (\"userId\") ",
            "CREATE INDEX \"IDX_180710fead1c94ca499c57a7d4\" ON \"issue_comment\" (\"issueId\") ",
            "CREATE INDEX \"IDX_53d04c07c3f4f54eae372ed665\" ON \"issue\" (\"issueType\") ",
            "CREATE INDEX \"IDX_276e20d053f3cff1645803c95d\" ON \"issue\" (\"mediaId\") ",
            "CREATE INDEX \"IDX_10b17b49d1ee77e7184216001e\" ON \"issue\" (\"createdById\") ",
            "CREATE INDEX \"IDX_da88a1019c850d1a7b143ca02e\" ON \"issue\" (\"modifiedById\") ",
            "CREATE INDEX \"IDX_6f14737e346d6b27d8e50d2157\" ON \"season_request\" (\"requestId\") ",
            "CREATE INDEX \"IDX_a1aa713f41c99e9d10c48da75a\" ON \"media_request\" (\"mediaId\") ",
            "CREATE INDEX \"IDX_6997bee94720f1ecb7f3113709\" ON \"media_request\" (\"requestedById\") ",
            "CREATE INDEX \"IDX_f4fc4efa14c3ba2b29c4525fa1\" ON \"media_request\" (\"modifiedById\") ",
            "CREATE INDEX \"IDX_03f7958328e311761b0de675fb\" ON \"user_push_subscription\" (\"userId\") ",
            "CREATE INDEX \"IDX_09b94c932e84635c5461f3c0a9\" ON \"blocklist\" (\"tmdbId\") ",
            "CREATE INDEX \"IDX_356721a49f145aa439c16e6b99\" ON \"blocklist\" (\"userId\") ",
            "CREATE INDEX \"IDX_087099b39600be695591da9a49\" ON \"season\" (\"mediaId\") ",
            "ALTER TABLE \"blocklist\" ADD CONSTRAINT \"FK_356721a49f145aa439c16e6b999\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE NO ACTION ON UPDATE NO ACTION",
            "ALTER TABLE \"blocklist\" ADD CONSTRAINT \"FK_5c8af2d0e83b3be6d250eccc19d\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
        ],
    },
    Migration {
        timestamp: 1_771_337_333_450,
        name: "RecoveryLinkExpirationDateTime1771337333450",
        queries: &[
            "ALTER TABLE \"user\" ALTER COLUMN \"recoveryLinkExpirationDate\" TYPE TIMESTAMP WITH TIME ZONE",
        ],
    },
    Migration {
        timestamp: 1_772_000_000_000,
        name: "FixBlocklistIdDefault1772000000000",
        queries: &[
            "ALTER TABLE \"blocklist\" ALTER COLUMN \"id\" SET DEFAULT nextval('public.\"blocklist_id_seq\"'::regclass)",
            "SELECT setval('public.\"blocklist_id_seq\"', COALESCE((SELECT MAX(\"id\") FROM \"blocklist\"), 0) + 1, false)",
        ],
    },
    Migration {
        timestamp: 1_772_048_000_333,
        name: "AddMediaTypeToUniqueConstraints1772048000333",
        queries: &[
            "ALTER TABLE \"watchlist\" DROP CONSTRAINT \"UNIQUE_USER_DB\"",
            "ALTER TABLE \"watchlist\" ADD CONSTRAINT \"UNIQUE_USER_DB\" UNIQUE (\"tmdbId\", \"mediaType\", \"requestedById\")",
            "CREATE SEQUENCE IF NOT EXISTS \"blocklist_id_seq\" OWNED BY \"blocklist\".\"id\"",
            "ALTER TABLE \"blocklist\" ALTER COLUMN \"id\" SET DEFAULT nextval('\"blocklist_id_seq\"')",
            "ALTER TABLE \"blocklist\" DROP CONSTRAINT \"UQ_6bbafa28411e6046421991ea21c\"",
            "ALTER TABLE \"blocklist\" ADD CONSTRAINT \"UQ_81504e02db89b4c1e3152729fa6\" UNIQUE (\"tmdbId\", \"mediaType\")",
        ],
    },
    Migration {
        timestamp: 1_777_045_867_383,
        name: "UpgradeConnectTypeORM1777045867383",
        queries: &[
            "ALTER TABLE \"session\" ADD \"destroyedAt\" TIMESTAMP",
        ],
    },
    Migration {
        timestamp: 1_779_783_365_432,
        name: "AddDiscordIdsColumn1779783365432",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"discordIds\" text",
            "UPDATE \"user_settings\" SET \"discordIds\" = '[\"' || \"discordId\" || '\"]' WHERE \"discordId\" IS NOT NULL AND \"discordId\" != ''",
            "ALTER TABLE \"user_settings\" DROP COLUMN \"discordId\"",
        ],
    },
    Migration {
        timestamp: 1_781_732_098_511,
        name: "AddIgnoreQuotaToMediaRequest1781732098511",
        queries: &[
            "ALTER TABLE \"media_request\" ADD \"ignoreQuota\" boolean NOT NULL DEFAULT false",
        ],
    },
    Migration {
        timestamp: 1_784_100_000_000,
        name: "AddTraktUserSettings1784100000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"traktAccessToken\" character varying",
            "ALTER TABLE \"user_settings\" ADD \"traktRefreshToken\" character varying",
            "ALTER TABLE \"user_settings\" ADD \"traktTokenExpiresAt\" bigint",
            "ALTER TABLE \"user_settings\" ADD \"traktUsername\" character varying",
        ],
    },
    Migration {
        timestamp: 1_784_200_000_000,
        name: "AddHideTraktWatchedUserSetting1784200000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"hideTraktWatched\" boolean NOT NULL DEFAULT false",
        ],
    },
    Migration {
        timestamp: 1_784_300_000_000,
        name: "AddDiscoverFilterDefaultsUserSetting1784300000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"discoverFilterDefaults\" text",
            "
      UPDATE \"user_settings\"
      SET \"discoverFilterDefaults\" = '{\"ignoreWatched\":true}'
      WHERE \"hideTraktWatched\" = true
    ",
            "ALTER TABLE \"user_settings\" DROP COLUMN \"hideTraktWatched\"",
        ],
    },
    Migration {
        timestamp: 1_784_400_000_000,
        name: "AddDiscoverSliderSort1784400000000",
        queries: &[
            "ALTER TABLE \"discover_slider\" ADD \"sort\" character varying",
        ],
    },
    Migration {
        timestamp: 1_784_500_000_000,
        name: "AddTraktUserIdUserSetting1784500000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"traktUserId\" character varying",
            "CREATE UNIQUE INDEX \"UQ_user_settings_traktUserId\" ON \"user_settings\" (\"traktUserId\") WHERE \"traktUserId\" IS NOT NULL",
        ],
    },
    Migration {
        timestamp: 1_785_250_000_000,
        name: "AddEpisodeRequests1785250000000",
        queries: &[
            "ALTER TABLE \"media_request\" ADD \"episodeSelectionType\" character varying",
            "ALTER TABLE \"media_request\" ADD \"episodeStartTvdbId\" integer",
            "ALTER TABLE \"media_request\" ADD \"episodeEndTvdbId\" integer",
            "ALTER TABLE \"media_request\" ADD \"tvQuotaUnits\" integer NOT NULL DEFAULT 0",
            "UPDATE \"media_request\" SET \"tvQuotaUnits\" = (SELECT COUNT(*)::integer FROM \"season_request\" WHERE \"season_request\".\"requestId\" = \"media_request\".\"id\") WHERE \"type\" = 'tv'",
            "CREATE TABLE \"episode_request\" (\"id\" SERIAL NOT NULL, \"tvdbId\" integer NOT NULL, \"seasonNumber\" integer NOT NULL, \"episodeNumber\" integer NOT NULL, \"title\" character varying, \"airDate\" character varying, \"status\" integer NOT NULL DEFAULT 1, \"searchTriggeredAt\" TIMESTAMP WITH TIME ZONE, \"requestId\" integer, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), CONSTRAINT \"UQ_episode_request_request_tvdb\" UNIQUE (\"requestId\", \"tvdbId\"), CONSTRAINT \"PK_episode_request\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_episode_request_tvdb\" ON \"episode_request\" (\"tvdbId\")",
            "CREATE INDEX \"IDX_episode_request_request\" ON \"episode_request\" (\"requestId\")",
            "ALTER TABLE \"episode_request\" ADD CONSTRAINT \"FK_episode_request_request\" FOREIGN KEY (\"requestId\") REFERENCES \"media_request\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
        ],
    },
    Migration {
        timestamp: 1_785_300_000_000,
        name: "AddReleaseCalendar1785300000000",
        queries: &[
            "CREATE TABLE \"release_occurrence\" (\"id\" SERIAL NOT NULL, \"source\" character varying NOT NULL, \"sourceServerId\" integer NOT NULL, \"sourceItemId\" integer NOT NULL, \"sourceSeriesId\" integer, \"mediaType\" character varying NOT NULL, \"tmdbId\" integer, \"tvdbId\" integer, \"mediaId\" integer, \"title\" character varying NOT NULL, \"subtitle\" character varying, \"seasonNumber\" integer, \"episodeNumber\" integer, \"dateType\" character varying NOT NULL, \"startsAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"allDay\" boolean NOT NULL DEFAULT false, \"monitored\" boolean NOT NULL DEFAULT true, \"hasFile\" boolean NOT NULL DEFAULT false, \"is4k\" boolean NOT NULL DEFAULT false, \"sourceUrl\" character varying, \"rawDates\" text, \"firstSeenAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"lastSeenAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"missingSince\" TIMESTAMP WITH TIME ZONE, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), CONSTRAINT \"UQ_release_occurrence_source_item_date_type\" UNIQUE (\"source\", \"sourceServerId\", \"sourceItemId\", \"dateType\"), CONSTRAINT \"PK_release_occurrence\" PRIMARY KEY (\"id\"))",
            "ALTER TABLE \"release_occurrence\" ADD CONSTRAINT \"FK_release_occurrence_media\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE SET NULL ON UPDATE NO ACTION",
            "CREATE INDEX \"IDX_release_occurrence_media\" ON \"release_occurrence\" (\"mediaId\")",
            "CREATE INDEX \"IDX_release_occurrence_starts_at_media_type\" ON \"release_occurrence\" (\"startsAt\", \"mediaType\")",
            "CREATE INDEX \"IDX_release_occurrence_missing_since\" ON \"release_occurrence\" (\"missingSince\")",
            "CREATE INDEX \"IDX_release_occurrence_series_detection\" ON \"release_occurrence\" (\"sourceServerId\", \"sourceSeriesId\", \"seasonNumber\", \"episodeNumber\")",
            "CREATE TABLE \"release_date_change\" (\"id\" SERIAL NOT NULL, \"occurrenceId\" integer NOT NULL, \"oldStartsAt\" TIMESTAMP WITH TIME ZONE, \"newStartsAt\" TIMESTAMP WITH TIME ZONE, \"changeKind\" character varying NOT NULL, \"detectedAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"notifiable\" boolean NOT NULL DEFAULT false, \"metadata\" text, CONSTRAINT \"PK_release_date_change\" PRIMARY KEY (\"id\"))",
            "ALTER TABLE \"release_date_change\" ADD CONSTRAINT \"FK_release_date_change_occurrence\" FOREIGN KEY (\"occurrenceId\") REFERENCES \"release_occurrence\"(\"id\") ON DELETE CASCADE ON UPDATE NO ACTION",
            "CREATE INDEX \"IDX_release_date_change_occurrence\" ON \"release_date_change\" (\"occurrenceId\")",
        ],
    },
    Migration {
        timestamp: 1_785_700_000_000,
        name: "CreateDesktopAuthTickets1785700000000",
        queries: &[
            "CREATE TABLE \"desktop_auth_ticket\" (\"id\" SERIAL NOT NULL, \"userId\" integer NOT NULL, \"ticketDigest\" character varying(64) NOT NULL, \"challengeDigest\" character varying(64) NOT NULL, \"protocolVersion\" integer NOT NULL, \"expiresAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"consumedAt\" TIMESTAMP WITH TIME ZONE, CONSTRAINT \"UQ_desktop_auth_ticket_digest\" UNIQUE (\"ticketDigest\"), CONSTRAINT \"PK_desktop_auth_ticket\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_desktop_auth_ticket_user\" ON \"desktop_auth_ticket\" (\"userId\")",
            "CREATE INDEX \"IDX_desktop_auth_ticket_expires\" ON \"desktop_auth_ticket\" (\"expiresAt\")",
        ],
    },
    Migration {
        timestamp: 1_785_800_000_000,
        name: "BindDesktopTicketsToSession1785800000000",
        queries: &[
            "DELETE FROM \"desktop_auth_ticket\"",
            "ALTER TABLE \"desktop_auth_ticket\" ADD \"sessionId\" character varying(255) NOT NULL",
        ],
    },
    Migration {
        timestamp: 1_785_900_000_000,
        name: "AddReleaseSyncState1785900000000",
        queries: &[
            "CREATE TABLE \"release_sync_state\" (\"id\" SERIAL NOT NULL, \"source\" character varying NOT NULL, \"sourceServerId\" integer NOT NULL, \"lastSuccessfulIncrementalAt\" TIMESTAMP WITH TIME ZONE, \"lastSuccessfulBackfillAt\" TIMESTAMP WITH TIME ZONE, \"lastErrorAt\" TIMESTAMP WITH TIME ZONE, \"lastError\" text, \"leaseOwner\" character varying, \"leaseExpiresAt\" TIMESTAMP WITH TIME ZONE, CONSTRAINT \"UQ_release_sync_state_source_server\" UNIQUE (\"source\", \"sourceServerId\"), CONSTRAINT \"PK_release_sync_state\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_release_sync_state_lease_expires_at\" ON \"release_sync_state\" (\"leaseExpiresAt\")",
        ],
    },
    Migration {
        timestamp: 1_785_910_000_000,
        name: "AddReleaseSyncFence1785910000000",
        queries: &[
            "ALTER TABLE \"release_sync_state\" ADD \"leaseFence\" integer NOT NULL DEFAULT 0",
        ],
    },
    Migration {
        timestamp: 1_786_000_000_000,
        name: "AddAnilistUserSettings1786000000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"anilistAccessToken\" character varying",
            "ALTER TABLE \"user_settings\" ADD \"anilistTokenExpiresAt\" bigint",
            "ALTER TABLE \"user_settings\" ADD \"anilistUsername\" character varying",
            "ALTER TABLE \"user_settings\" ADD \"anilistUserId\" character varying",
            "CREATE UNIQUE INDEX \"UQ_user_settings_anilistUserId\" ON \"user_settings\" (\"anilistUserId\") WHERE \"anilistUserId\" IS NOT NULL",
        ],
    },
    Migration {
        timestamp: 1_786_100_000_000,
        name: "AddUserMediaActionsEnabled1786100000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"mediaActionsTraktEnabled\" boolean",
            "ALTER TABLE \"user_settings\" ADD \"mediaActionsAnilistEnabled\" boolean",
        ],
    },
    Migration {
        timestamp: 1_786_200_000_000,
        name: "AddActiveOngoingEpisodeRequestConstraint1786200000000",
        queries: &[
            "ALTER TABLE \"media_request\" ADD \"ongoingEpisodeRequestKey\" character varying",
            "UPDATE \"media_request\" SET \"ongoingEpisodeRequestKey\" = CAST(\"media\".\"tmdbId\" AS TEXT) || ':' || CASE WHEN \"media_request\".\"is4k\" THEN '4k' ELSE 'sd' END FROM \"media\" WHERE \"media\".\"id\" = \"media_request\".\"mediaId\" AND \"media_request\".\"episodeSelectionType\" = 'after'",
            "UPDATE \"media_request\" AS \"request\" SET \"status\" = 3 WHERE \"episodeSelectionType\" = 'after' AND \"status\" NOT IN (3, 5) AND EXISTS (SELECT 1 FROM \"media_request\" AS \"earlier\" WHERE \"earlier\".\"episodeSelectionType\" = 'after' AND \"earlier\".\"status\" NOT IN (3, 5) AND \"earlier\".\"ongoingEpisodeRequestKey\" = \"request\".\"ongoingEpisodeRequestKey\" AND \"earlier\".\"id\" < \"request\".\"id\")",
            "CREATE UNIQUE INDEX \"IDX_media_request_active_ongoing_episode\" ON \"media_request\" (\"ongoingEpisodeRequestKey\") WHERE \"episodeSelectionType\" = 'after' AND \"status\" NOT IN (3, 5)",
        ],
    },
    Migration {
        timestamp: 1_786_200_000_000,
        name: "CreateJobExecutionState1786200000000",
        queries: &[
            "CREATE TABLE \"job_execution_state\" (\"jobId\" character varying(128) NOT NULL, \"lastStartedAt\" TIMESTAMP, \"lastSucceededAt\" TIMESTAMP, \"lastFailedAt\" TIMESTAMP, \"lastCancelledAt\" TIMESTAMP, \"lastFailureSummary\" character varying(512), \"consecutiveFailures\" integer NOT NULL DEFAULT 0, CONSTRAINT \"PK_job_execution_state\" PRIMARY KEY (\"jobId\"))",
        ],
    },
    Migration {
        timestamp: 1_787_000_000_000,
        name: "AddAutoCompleteSkippedEpisodeEndings1787000000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"autoCompleteSkippedEpisodeEndings\" boolean",
        ],
    },
    Migration {
        timestamp: 1_787_100_000_000,
        name: "AddAutoCompleteSkippedEpisodeThreshold1787100000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"autoCompleteSkippedEpisodeThreshold\" integer",
        ],
    },
    Migration {
        timestamp: 1_787_200_000_000,
        name: "AddServarrInterventions1787200000000",
        queries: &[
            "CREATE TABLE \"servarr_intervention\" (\"id\" SERIAL NOT NULL, \"serviceType\" character varying NOT NULL, \"serviceId\" integer NOT NULL, \"serviceName\" character varying NOT NULL, \"is4k\" boolean NOT NULL DEFAULT false, \"queueId\" integer NOT NULL, \"downloadId\" character varying, \"outputPath\" character varying, \"externalServiceId\" integer NOT NULL, \"mediaId\" integer NOT NULL, \"tmdbId\" integer NOT NULL, \"mediaType\" character varying NOT NULL, \"releaseTitle\" character varying NOT NULL, \"warningMessages\" text NOT NULL, \"manualImportCapable\" boolean NOT NULL DEFAULT false, \"state\" character varying NOT NULL DEFAULT 'active', \"resolution\" character varying, \"actedByUserId\" integer, \"cleanupError\" text, \"firstSeenAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"cleanupDeadlineAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"resolvedAt\" TIMESTAMP WITH TIME ZONE, \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), CONSTRAINT \"PK_servarr_intervention\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_servarr_intervention_queue\" ON \"servarr_intervention\" (\"serviceType\", \"serviceId\", \"queueId\")",
            "CREATE INDEX \"IDX_servarr_intervention_state_seen\" ON \"servarr_intervention\" (\"state\", \"firstSeenAt\")",
            "ALTER TABLE \"user_settings\" ADD \"servarrInterventionsSeenAt\" TIMESTAMP WITH TIME ZONE",
        ],
    },
    Migration {
        timestamp: 1_787_300_000_000,
        name: "AddSimklUserSettings1787300000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"simklAccessToken\" character varying",
            "ALTER TABLE \"user_settings\" ADD \"simklUsername\" character varying",
            "ALTER TABLE \"user_settings\" ADD \"simklUserId\" character varying",
            "ALTER TABLE \"user_settings\" ADD \"mediaActionsSimklEnabled\" boolean",
            "CREATE UNIQUE INDEX \"UQ_user_settings_simklUserId\" ON \"user_settings\" (\"simklUserId\") WHERE \"simklUserId\" IS NOT NULL",
        ],
    },
    Migration {
        timestamp: 1_787_310_000_000,
        name: "CreateSimklSyncCache1787310000000",
        queries: &[
            "CREATE TABLE \"simkl_sync_state\" (\"id\" SERIAL NOT NULL, \"activities\" text, \"initialSyncComplete\" boolean NOT NULL DEFAULT false, \"lastCheckedAt\" TIMESTAMP, \"lastSuccessfulSyncAt\" TIMESTAMP, \"lastError\" text, \"userId\" integer, CONSTRAINT \"REL_simkl_sync_state_user\" UNIQUE (\"userId\"), CONSTRAINT \"PK_simkl_sync_state\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_simkl_sync_state_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
            "CREATE TABLE \"simkl_sync_item\" (\"id\" SERIAL NOT NULL, \"simklId\" character varying NOT NULL, \"simklType\" character varying NOT NULL, \"tmdbId\" integer, \"tvdbId\" integer, \"slug\" character varying, \"title\" character varying NOT NULL, \"year\" integer, \"posterPath\" character varying, \"animeType\" character varying, \"status\" character varying NOT NULL, \"userRating\" double precision, \"addedAt\" TIMESTAMP, \"lastWatchedAt\" TIMESTAMP, \"watchedEpisodeCount\" integer, \"totalEpisodeCount\" integer, \"userId\" integer, CONSTRAINT \"PK_simkl_sync_item\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_simkl_sync_item_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
            "CREATE UNIQUE INDEX \"IDX_simkl_item_identity\" ON \"simkl_sync_item\" (\"userId\", \"simklType\", \"simklId\")",
            "CREATE INDEX \"IDX_simkl_item_status\" ON \"simkl_sync_item\" (\"userId\", \"status\")",
            "CREATE INDEX \"IDX_simkl_item_tmdb\" ON \"simkl_sync_item\" (\"userId\", \"tmdbId\")",
        ],
    },
    Migration {
        timestamp: 1_787_400_000_000,
        name: "CreateMappingGap1787400000000",
        queries: &[
            "CREATE TABLE \"mapping_gap\" (\"id\" SERIAL NOT NULL, \"namespace\" character varying NOT NULL, \"externalId\" character varying NOT NULL, \"season\" integer NOT NULL DEFAULT -1, \"title\" character varying, \"year\" integer, \"mediaType\" character varying, \"discoverSource\" character varying, \"reason\" character varying NOT NULL DEFAULT 'unresolved', \"status\" character varying NOT NULL DEFAULT 'open', \"rejectedTarget\" character varying, \"sourceKey\" character varying, \"hitCount\" integer NOT NULL DEFAULT 1, \"firstSeenAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"lastSeenAt\" TIMESTAMP WITH TIME ZONE NOT NULL, CONSTRAINT \"PK_mapping_gap\" PRIMARY KEY (\"id\"))",
            "CREATE UNIQUE INDEX \"IDX_mapping_gap_identity\" ON \"mapping_gap\" (\"namespace\", \"externalId\", \"season\")",
            "CREATE INDEX \"IDX_mapping_gap_queue\" ON \"mapping_gap\" (\"status\", \"hitCount\")",
            "CREATE INDEX \"IDX_mapping_gap_source\" ON \"mapping_gap\" (\"discoverSource\")",
        ],
    },
    Migration {
        timestamp: 1_787_410_000_000,
        name: "CreateMappingGraph1787410000000",
        queries: &[
            "CREATE TABLE \"mapping_cluster\" (\"id\" SERIAL NOT NULL, \"kind\" character varying NOT NULL, \"canonicalTmdbId\" integer, \"canonicalTmdbType\" character varying, \"title\" character varying, \"year\" integer, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL, CONSTRAINT \"PK_mapping_cluster\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_mapping_cluster_canonical\" ON \"mapping_cluster\" (\"canonicalTmdbType\", \"canonicalTmdbId\")",
            "CREATE TABLE \"mapping_link\" (\"id\" SERIAL NOT NULL, \"clusterId\" integer NOT NULL, \"namespace\" character varying NOT NULL, \"externalId\" character varying NOT NULL, \"season\" integer NOT NULL DEFAULT -1, \"confidence\" integer NOT NULL, \"sourceKey\" character varying NOT NULL, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL, CONSTRAINT \"PK_mapping_link\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_mapping_link_cluster\" FOREIGN KEY (\"clusterId\") REFERENCES \"mapping_cluster\"(\"id\") ON DELETE CASCADE)",
            "CREATE UNIQUE INDEX \"IDX_mapping_link_identity\" ON \"mapping_link\" (\"namespace\", \"externalId\", \"season\", \"clusterId\")",
            "CREATE INDEX \"IDX_mapping_link_lookup\" ON \"mapping_link\" (\"namespace\", \"externalId\")",
            "CREATE TABLE \"mapping_episode_rule\" (\"id\" SERIAL NOT NULL, \"clusterId\" integer NOT NULL, \"sourceNamespace\" character varying NOT NULL, \"sourceExternalId\" character varying, \"sourceSeason\" integer NOT NULL DEFAULT -1, \"sourceRange\" character varying NOT NULL, \"targetNamespace\" character varying NOT NULL, \"targetExternalId\" character varying, \"targetSeason\" integer NOT NULL DEFAULT -1, \"targetRange\" character varying NOT NULL, \"ratio\" integer NOT NULL DEFAULT 1, \"confidence\" integer NOT NULL, \"sourceKey\" character varying NOT NULL, \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL, CONSTRAINT \"PK_mapping_episode_rule\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_mapping_episode_rule_cluster\" FOREIGN KEY (\"clusterId\") REFERENCES \"mapping_cluster\"(\"id\") ON DELETE CASCADE)",
            "CREATE INDEX \"IDX_mapping_episode_rule_lookup\" ON \"mapping_episode_rule\" (\"clusterId\", \"sourceNamespace\", \"targetNamespace\")",
            "CREATE TABLE \"mapping_override\" (\"id\" SERIAL NOT NULL, \"fromNamespace\" character varying NOT NULL, \"fromExternalId\" character varying NOT NULL, \"fromSeason\" integer NOT NULL DEFAULT -1, \"toNamespace\" character varying NOT NULL, \"toExternalId\" character varying NOT NULL, \"toSeason\" integer NOT NULL DEFAULT -1, \"note\" character varying, \"createdByUserId\" integer, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL, CONSTRAINT \"PK_mapping_override\" PRIMARY KEY (\"id\"))",
            "CREATE UNIQUE INDEX \"IDX_mapping_override_identity\" ON \"mapping_override\" (\"fromNamespace\", \"fromExternalId\", \"fromSeason\", \"toNamespace\")",
            "CREATE TABLE \"mapping_source\" (\"id\" SERIAL NOT NULL, \"key\" character varying NOT NULL, \"kind\" character varying NOT NULL, \"enabled\" boolean NOT NULL DEFAULT true, \"priority\" integer NOT NULL DEFAULT 100, \"trust\" integer NOT NULL DEFAULT 50, \"namespaceTrust\" text, \"format\" character varying, \"mirrors\" text, \"fieldMap\" text, \"namespaceMap\" text, \"licence\" character varying, \"legalNote\" text, \"version\" character varying, \"etag\" character varying, \"lastModified\" character varying, \"lastFetchedAt\" TIMESTAMP WITH TIME ZONE, \"lastSuccessAt\" TIMESTAMP WITH TIME ZONE, \"lastError\" text, \"entryCount\" integer, \"costClass\" character varying NOT NULL DEFAULT 'both', \"rps\" double precision NOT NULL DEFAULT 2, \"burst\" integer NOT NULL DEFAULT 4, \"concurrency\" integer NOT NULL DEFAULT 2, \"dailyQuota\" integer, \"batchSize\" integer, \"backpressure\" character varying NOT NULL DEFAULT 'none', \"circuitState\" character varying NOT NULL DEFAULT 'closed', \"circuitOpenedAt\" TIMESTAMP WITH TIME ZONE, \"consecutiveFailures\" integer NOT NULL DEFAULT 0, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL, CONSTRAINT \"PK_mapping_source\" PRIMARY KEY (\"id\"), CONSTRAINT \"UQ_mapping_source_key\" UNIQUE (\"key\"))",
            "CREATE INDEX \"IDX_mapping_source_kind\" ON \"mapping_source\" (\"kind\", \"enabled\")",
            "CREATE TABLE \"mapping_source_usage\" (\"id\" SERIAL NOT NULL, \"sourceKey\" character varying NOT NULL, \"day\" character varying NOT NULL, \"requests\" integer NOT NULL DEFAULT 0, \"failures\" integer NOT NULL DEFAULT 0, \"itemsResolved\" integer NOT NULL DEFAULT 0, CONSTRAINT \"PK_mapping_source_usage\" PRIMARY KEY (\"id\"))",
            "CREATE UNIQUE INDEX \"IDX_mapping_source_usage_day\" ON \"mapping_source_usage\" (\"sourceKey\", \"day\")",
        ],
    },
    Migration {
        timestamp: 1_787_420_000_000,
        name: "AddMappingGapSuggestion1787420000000",
        queries: &[
            "ALTER TABLE \"mapping_gap\" ADD COLUMN \"suggestedTarget\" character varying",
            "ALTER TABLE \"mapping_gap\" ADD COLUMN \"suggestedConfidence\" integer",
            "ALTER TABLE \"mapping_gap\" ADD COLUMN \"suggestedBy\" character varying",
        ],
    },
    Migration {
        timestamp: 1_787_430_000_000,
        name: "IndexMappingSourceKey1787430000000",
        queries: &[
            "CREATE INDEX \"IDX_mapping_link_sourceKey\" ON \"mapping_link\" (\"sourceKey\")",
            "CREATE INDEX \"IDX_mapping_episode_rule_sourceKey\" ON \"mapping_episode_rule\" (\"sourceKey\")",
        ],
    },
    Migration {
        timestamp: 1_787_440_000_000,
        name: "MappingLinkProvenance1787440000000",
        queries: &[
            "DROP INDEX IF EXISTS \"IDX_mapping_link_identity\"",
            "CREATE UNIQUE INDEX \"IDX_mapping_link_identity\" ON \"mapping_link\" (\"namespace\", \"externalId\", \"season\", \"clusterId\", \"sourceKey\")",
        ],
    },
    Migration {
        timestamp: 1_787_500_000_000,
        name: "AddWatchAheadEpisodeRequests1787500000000",
        queries: &[
            "ALTER TABLE \"media_request\" ADD \"watchAheadCount\" integer",
            "ALTER TABLE \"user_settings\" ADD \"watchAheadEpisodeCount\" integer",
            "DROP INDEX \"IDX_media_request_active_ongoing_episode\"",
            "CREATE UNIQUE INDEX \"IDX_media_request_active_ongoing_episode\" ON \"media_request\" (\"ongoingEpisodeRequestKey\") WHERE \"episodeSelectionType\" IN ('after', 'watchAhead') AND \"status\" NOT IN (3, 5)",
        ],
    },
    Migration {
        timestamp: 1_787_510_000_000,
        name: "RemapDiscoverSliderTypes1787510000000",
        queries: &[
            "UPDATE \"discover_slider\" SET \"type\" = \"type\" + 979 WHERE \"type\" >= 22 AND \"type\" < 1001",
        ],
    },
    Migration {
        timestamp: 1_789_257_612_345,
        name: "RemapOverseerrDeletedStatus1789257612345",
        queries: &[
            "UPDATE \"season\" SET \"status\" = 7 WHERE \"status\" = 6",
            "UPDATE \"season\" SET \"status4k\" = 7 WHERE \"status4k\" = 6",
            "UPDATE \"media\" SET \"status\" = 7 WHERE \"status\" = 6 AND NOT EXISTS (SELECT 1 FROM \"blocklist\" WHERE \"blocklist\".\"tmdbId\" = \"media\".\"tmdbId\" AND \"blocklist\".\"mediaType\" = \"media\".\"mediaType\")",
            "UPDATE \"media\" SET \"status4k\" = 7 WHERE \"status4k\" = 6 AND NOT EXISTS (SELECT 1 FROM \"blocklist\" WHERE \"blocklist\".\"tmdbId\" = \"media\".\"tmdbId\" AND \"blocklist\".\"mediaType\" = \"media\".\"mediaType\")",
        ],
    },
    Migration {
        timestamp: 1_789_300_000_000,
        name: "RebuildMappingTables1789300000000",
        queries: &[
            "CREATE TABLE \"mapping_dataset\" (\"key\" character varying NOT NULL, \"enabled\" boolean NOT NULL DEFAULT true, \"generation\" integer NOT NULL DEFAULT 0, \"edgeCount\" integer, \"version\" character varying, \"etag\" character varying, \"lastModified\" character varying, \"lastFetchedAt\" TIMESTAMP WITH TIME ZONE, \"lastSuccessAt\" TIMESTAMP WITH TIME ZONE, \"lastError\" text, CONSTRAINT \"PK_mapping_dataset\" PRIMARY KEY (\"key\"))",
            "CREATE TABLE \"mapping_edge\" (\"id\" SERIAL NOT NULL, \"dataset\" character varying NOT NULL, \"generation\" integer NOT NULL, \"srcNs\" character varying NOT NULL, \"srcId\" character varying NOT NULL, \"srcScope\" character varying NOT NULL DEFAULT '', \"dstNs\" character varying NOT NULL, \"dstId\" character varying NOT NULL, \"dstScope\" character varying NOT NULL DEFAULT '', \"srcRange\" character varying, \"dstRange\" character varying, CONSTRAINT \"PK_mapping_edge\" PRIMARY KEY (\"id\"))",
            "CREATE INDEX \"IDX_mapping_edge_source\" ON \"mapping_edge\" (\"srcNs\", \"srcId\")",
            "CREATE INDEX \"IDX_mapping_edge_generation\" ON \"mapping_edge\" (\"dataset\", \"generation\")",
            "CREATE TABLE \"mapping_resolution\" (\"id\" SERIAL NOT NULL, \"srcNs\" character varying NOT NULL, \"srcId\" character varying NOT NULL, \"mediaType\" character varying NOT NULL DEFAULT '', \"tmdbId\" integer, \"tmdbType\" character varying, \"origin\" character varying NOT NULL, \"title\" character varying, \"year\" integer, \"discoverSource\" character varying, \"detail\" character varying, \"hitCount\" integer NOT NULL DEFAULT 0, \"createdByUserId\" integer, \"checkedAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL, \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL, CONSTRAINT \"PK_mapping_resolution\" PRIMARY KEY (\"id\"))",
            "CREATE UNIQUE INDEX \"IDX_mapping_resolution_identity\" ON \"mapping_resolution\" (\"srcNs\", \"srcId\", \"mediaType\")",
            "CREATE INDEX \"IDX_mapping_resolution_list\" ON \"mapping_resolution\" (\"origin\", \"hitCount\")",
            "INSERT INTO \"mapping_resolution\" (\"srcNs\", \"srcId\", \"mediaType\", \"tmdbId\", \"tmdbType\", \"origin\", \"detail\", \"hitCount\", \"createdByUserId\", \"checkedAt\", \"createdAt\", \"updatedAt\") SELECT \"fromNamespace\", \"fromExternalId\", '', CASE WHEN \"toExternalId\" = '' THEN NULL ELSE CAST(\"toExternalId\" AS integer) END, CASE WHEN \"toExternalId\" = '' THEN NULL WHEN \"toNamespace\" = 'tmdb_movie' THEN 'movie' ELSE 'tv' END, 'manual', \"note\", 0, \"createdByUserId\", \"updatedAt\", \"createdAt\", \"updatedAt\" FROM \"mapping_override\" WHERE \"toNamespace\" IN ('tmdb_movie', 'tmdb_show') AND \"fromSeason\" = -1 AND \"fromNamespace\" IN ('tmdb_movie', 'tmdb_show', 'tvdb_movie', 'tvdb_show', 'imdb', 'anidb', 'anilist', 'mal', 'simkl', 'trakt') AND (\"toExternalId\" = '' OR \"toExternalId\" ~ '^[0-9]+$') ORDER BY (\"toExternalId\" = '') ASC, \"updatedAt\" DESC ON CONFLICT DO NOTHING",
            "DROP TABLE \"mapping_source_usage\"",
            "DROP TABLE \"mapping_source\"",
            "DROP TABLE \"mapping_override\"",
            "DROP TABLE \"mapping_episode_rule\"",
            "DROP TABLE \"mapping_link\"",
            "DROP TABLE \"mapping_cluster\"",
            "DROP TABLE \"mapping_gap\"",
        ],
    },
    Migration {
        timestamp: 1_789_400_000_000,
        name: "AddWatchAheadMonitorTracking1789400000000",
        queries: &[
            "ALTER TABLE \"episode_request\" ADD \"monitoredAt\" TIMESTAMP WITH TIME ZONE",
            "ALTER TABLE \"episode_request\" ADD \"unmonitoredAt\" TIMESTAMP WITH TIME ZONE",
            "ALTER TABLE \"media_request\" ADD \"watchAheadInactiveAt\" TIMESTAMP WITH TIME ZONE",
        ],
    },
    Migration {
        timestamp: 1_789_500_000_000,
        name: "AddSimklRefreshToken1789500000000",
        queries: &[
            "ALTER TABLE \"user_settings\" ADD \"simklRefreshToken\" character varying",
            "ALTER TABLE \"user_settings\" ADD \"simklTokenExpiresAt\" bigint",
        ],
    },
    Migration {
        timestamp: 1_789_600_000_000,
        name: "AddSimklWatchedEpisodes1789600000000",
        queries: &[
            "ALTER TABLE \"simkl_sync_item\" ADD \"watchedEpisodes\" text",
            "UPDATE \"simkl_sync_state\" SET \"initialSyncComplete\" = false",
        ],
    },
    Migration {
        timestamp: 1_789_700_000_000,
        name: "BackfillWatchAheadMonitoredAt1789700000000",
        queries: &[
            "UPDATE \"episode_request\" SET \"monitoredAt\" = \"createdAt\" WHERE \"monitoredAt\" IS NULL AND \"requestId\" IN (SELECT \"id\" FROM \"media_request\" WHERE \"episodeSelectionType\" = 'watchAhead')",
        ],
    },
    Migration {
        timestamp: 1_789_800_000_000,
        name: "AddRequestMetadataLanguage1789800000000",
        queries: &["ALTER TABLE \"media_request\" ADD \"metadataLanguageId\" integer"],
    },
    Migration {
        timestamp: 1_789_900_000_000,
        name: "AddAiConnections1789900000000",
        queries: &[
            "CREATE TABLE \"ai_connection\" (\"id\" SERIAL NOT NULL, \"kind\" character varying NOT NULL, \"baseUrl\" character varying, \"model\" character varying, \"credentials\" text, \"clientId\" character varying, \"accountSubject\" character varying, \"accountEmail\" character varying, \"accountName\" character varying, \"status\" character varying NOT NULL DEFAULT 'ok', \"lastError\" text, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"lastUsedAt\" TIMESTAMP WITH TIME ZONE, \"userId\" integer, CONSTRAINT \"REL_ai_connection_user\" UNIQUE (\"userId\"), CONSTRAINT \"PK_ai_connection\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_ai_connection_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
            "CREATE TABLE \"ai_user_settings\" (\"id\" SERIAL NOT NULL, \"useOwnConnection\" boolean NOT NULL DEFAULT false, \"model\" character varying, \"useHistory\" boolean NOT NULL DEFAULT false, \"historyConsentAt\" TIMESTAMP WITH TIME ZONE, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"userId\" integer NOT NULL, CONSTRAINT \"REL_ai_user_settings_user\" UNIQUE (\"userId\"), CONSTRAINT \"PK_ai_user_settings\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_ai_user_settings_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
        ],
    },
    Migration {
        timestamp: 1_790_000_000_000,
        name: "AddAiRecommendations1790000000000",
        queries: &[
            "CREATE TABLE \"ai_run\" (\"id\" SERIAL NOT NULL, \"stage\" character varying NOT NULL, \"request\" text NOT NULL, \"result\" text, \"error\" text, \"source\" character varying NOT NULL, \"model\" character varying, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"userId\" integer NOT NULL, CONSTRAINT \"PK_ai_run\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_ai_run_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
            "CREATE INDEX \"IDX_ai_run_user_created\" ON \"ai_run\" (\"userId\", \"createdAt\") ",
            "CREATE TABLE \"ai_feedback\" (\"id\" SERIAL NOT NULL, \"mediaType\" character varying NOT NULL, \"tmdbId\" integer NOT NULL, \"kind\" character varying NOT NULL, \"title\" character varying NOT NULL DEFAULT '', \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"userId\" integer NOT NULL, CONSTRAINT \"UQ_ai_feedback_user_title\" UNIQUE (\"userId\", \"mediaType\", \"tmdbId\"), CONSTRAINT \"PK_ai_feedback\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_ai_feedback_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
            "CREATE TABLE \"ai_taste\" (\"id\" SERIAL NOT NULL, \"card\" text NOT NULL, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"userId\" integer NOT NULL, CONSTRAINT \"REL_ai_taste_user\" UNIQUE (\"userId\"), CONSTRAINT \"PK_ai_taste\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_ai_taste_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
        ],
    },
    Migration {
        timestamp: 1_790_100_000_000,
        name: "UniqueAiServerConnection1790100000000",
        queries: &[
            "DELETE FROM \"ai_connection\" WHERE \"userId\" IS NULL AND \"id\" <> (SELECT MIN(\"id\") FROM \"ai_connection\" WHERE \"userId\" IS NULL)",
            "CREATE UNIQUE INDEX \"UQ_ai_connection_server\" ON \"ai_connection\" ((1)) WHERE \"userId\" IS NULL",
        ],
    },
    Migration {
        timestamp: 1_790_200_000_000,
        name: "AiStateVersions1790200000000",
        queries: &[
            "ALTER TABLE \"ai_connection\" ADD \"sessionVersion\" integer NOT NULL DEFAULT 0",
            "ALTER TABLE \"ai_feedback\" ADD \"version\" integer NOT NULL DEFAULT 1",
            "ALTER TABLE \"ai_feedback\" ADD \"learnedVersion\" integer NOT NULL DEFAULT 0",
            "ALTER TABLE \"ai_taste\" ADD \"version\" integer NOT NULL DEFAULT 1",
        ],
    },
    Migration {
        timestamp: 1_790_300_000_000,
        name: "AiInsights1790300000000",
        queries: &[
            "ALTER TABLE \"ai_run\" ADD \"origin\" character varying NOT NULL DEFAULT 'manual'",
            "ALTER TABLE \"ai_run\" ADD \"inputTokens\" integer NOT NULL DEFAULT 0",
            "ALTER TABLE \"ai_run\" ADD \"outputTokens\" integer NOT NULL DEFAULT 0",
            "UPDATE \"ai_run\" SET \"origin\" = 'row' WHERE \"request\" LIKE '%\"row\":true%'",
            "ALTER TABLE \"ai_user_settings\" ADD \"weeklyPicks\" boolean NOT NULL DEFAULT true",
            "ALTER TABLE \"ai_user_settings\" ADD \"lastActiveAt\" TIMESTAMP WITH TIME ZONE",
            "CREATE TABLE \"ai_pick\" (\"id\" SERIAL NOT NULL, \"mediaType\" character varying NOT NULL, \"tmdbId\" integer NOT NULL, \"title\" character varying NOT NULL DEFAULT '', \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"runId\" integer NOT NULL, \"userId\" integer NOT NULL, CONSTRAINT \"PK_ai_pick\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_ai_pick_run\" FOREIGN KEY (\"runId\") REFERENCES \"ai_run\"(\"id\") ON DELETE CASCADE, CONSTRAINT \"FK_ai_pick_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
            "CREATE INDEX \"IDX_ai_pick_user_title\" ON \"ai_pick\" (\"userId\", \"mediaType\", \"tmdbId\") ",
            "CREATE INDEX \"IDX_ai_pick_run\" ON \"ai_pick\" (\"runId\") ",
            "CREATE TABLE \"ai_signal\" (\"id\" SERIAL NOT NULL, \"mediaType\" character varying NOT NULL, \"tmdbId\" integer NOT NULL, \"kind\" character varying NOT NULL, \"rating\" integer, \"title\" character varying NOT NULL DEFAULT '', \"model\" character varying, \"learned\" boolean NOT NULL DEFAULT false, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"userId\" integer NOT NULL, CONSTRAINT \"UQ_ai_signal_user_title_kind\" UNIQUE (\"userId\", \"mediaType\", \"tmdbId\", \"kind\"), CONSTRAINT \"PK_ai_signal\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_ai_signal_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\"(\"id\") ON DELETE CASCADE)",
        ],
    },
    Migration {
        timestamp: 1_790_400_000_000,
        name: "AiHistoryIgnore1790400000000",
        queries: &["CREATE TABLE \"ai_history_ignore\" (\"userId\" integer NOT NULL, \"mediaType\" varchar NOT NULL, \"tmdbId\" integer NOT NULL, PRIMARY KEY (\"userId\", \"mediaType\", \"tmdbId\"), CONSTRAINT \"FK_ai_history_ignore_user\" FOREIGN KEY (\"userId\") REFERENCES \"user\" (\"id\") ON DELETE CASCADE)"],
    },
    Migration {
        timestamp: 1_790_500_000_000,
        name: "UserShowAdultContent1790500000000",
        queries: &["ALTER TABLE \"user_settings\" ADD \"showAdultContent\" boolean"],
    },
    Migration {
        timestamp: 1_790_600_000_000,
        name: "AddInterventionTrackChecks1790600000000",
        queries: &[
            "ALTER TABLE \"servarr_intervention\" ADD \"kind\" character varying NOT NULL DEFAULT 'queue'",
            "ALTER TABLE \"servarr_intervention\" ADD \"episodeFileId\" integer",
            "ALTER TABLE \"servarr_intervention\" ADD \"historyId\" integer",
            "CREATE INDEX \"IDX_servarr_intervention_file\" ON \"servarr_intervention\" (\"serviceId\", \"episodeFileId\")",
        ],
    },
    Migration {
        timestamp: 1_794_666_034_616,
        name: "AddMediaPlexRatingKeys1794666034616",
        queries: &["ALTER TABLE \"media\" ADD \"plexRatingKeys\" text"],
    },
    // The first administrator is inserted as user 1.
    Migration {
        timestamp: 1_798_200_000_000,
        name: "AdvanceUserIdSequence1798200000000",
        queries: &[ADVANCE_USER_IDS],
    },
    Migration {
        timestamp: 1_798_300_000_000,
        name: "AddPerServiceRequests1798300000000",
        queries: &[
            "ALTER TABLE \"media_request\" ADD \"isServiceRequest\" boolean NOT NULL DEFAULT false",
            "CREATE TABLE \"media_service_status\" (\"id\" SERIAL NOT NULL, \"serviceId\" integer NOT NULL, \"status\" integer NOT NULL DEFAULT 1, \"externalServiceId\" integer, \"externalServiceSlug\" character varying, \"seasonStatuses\" text, \"createdAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"updatedAt\" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now(), \"mediaId\" integer NOT NULL, CONSTRAINT \"PK_media_service_status\" PRIMARY KEY (\"id\"), CONSTRAINT \"FK_media_service_status_media\" FOREIGN KEY (\"mediaId\") REFERENCES \"media\"(\"id\") ON DELETE CASCADE)",
            "CREATE UNIQUE INDEX \"UQ_media_service_status\" ON \"media_service_status\" (\"mediaId\", \"serviceId\")",
        ],
    },
    Migration {
        timestamp: 1_798_400_000_000,
        name: "AddRequestTargets1798400000000",
        queries: &[
            "ALTER TABLE \"user\" ADD \"requestTargets\" text",
            "ALTER TABLE \"media_request\" ADD \"requestGroup\" character varying",
            "CREATE INDEX \"IDX_media_request_requestGroup\" ON \"media_request\" (\"requestGroup\")",
        ],
    },
    Migration {
        timestamp: 1_798_500_000_000,
        name: "AddPlayVersion1798500000000",
        queries: &["ALTER TABLE \"user_settings\" ADD \"playVersion\" character varying"],
    },
];
