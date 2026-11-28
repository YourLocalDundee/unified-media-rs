-- Seed the quality ladder.
--
-- The baseline creates quality_tiers but never fills it: the 19 rows exist in the live database
-- because the old app writes them at runtime, so a database built from the schema alone has an empty
-- ladder and every release resolves to no tier at all. That was invisible while this app read
-- the old app's database and only surfaced once it had its own.
--
-- The ids are meaningful and referenced by quality_profiles.cutoff_quality_id, so they are stated
-- rather than autoincremented. Weights are not unique — WEBRip-480p and WEBDL-480p are both 3,
-- HDTV-720p ties with WEBRip-720p — which is why ordering elsewhere breaks ties on id.
--
-- Values are the live rows, read from a read-only snapshot on 2026-08-20. OR IGNORE so seeding a
-- database that already has them (one copied from the old app) is a no-op rather than a conflict.
INSERT OR IGNORE INTO quality_tiers (id, name, label, weight) VALUES
    (1,  'Unknown',            'Unknown',            1),
    (2,  'SDTV',               'SDTV',               2),
    (3,  'WEBRip-480p',        'WEBRip-480p',        3),
    (4,  'WEBDL-480p',         'WEBDL-480p',         3),
    (5,  'DVD',                'DVD',                4),
    (6,  'Bluray-480p',        'Bluray-480p',        5),
    (7,  'WEBRip-720p',        'WEBRip-720p',        7),
    (8,  'WEBDL-720p',         'WEBDL-720p',         8),
    (9,  'HDTV-720p',          'HDTV-720p',          7),
    (10, 'Bluray-720p',        'Bluray-720p',        9),
    (11, 'HDTV-1080p',         'HDTV-1080p',         10),
    (12, 'WEBRip-1080p',       'WEBRip-1080p',       11),
    (13, 'WEBDL-1080p',        'WEBDL-1080p',        12),
    (14, 'Bluray-1080p',       'Bluray-1080p',       13),
    (15, 'Bluray-1080p-Remux', 'Bluray-1080p-Remux', 14),
    (16, 'WEBDL-2160p',        'WEBDL-2160p',        15),
    (17, 'WEBRip-2160p',       'WEBRip-2160p',       15),
    (18, 'Bluray-2160p',       'Bluray-2160p',       17),
    (19, 'Bluray-2160p-Remux', 'Bluray-2160p-Remux', 18);
