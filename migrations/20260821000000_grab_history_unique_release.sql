-- One grab per (item, release). Phase 2.5.
--
-- The old app closes the same-item race with a compare-and-swap on monitored_items.status, which stops
-- two grab loops working the same item at once. What it cannot stop is two different paths — the
-- cron and an approve route, say — each deciding to grab the *same release* for one item. That
-- happened for real on 2026-08-16 and cost a duplicate 14.6 GB download; the old app answer is
-- dedupe.ts, a guard that runs at the finish line and deletes the loser after both have already
-- downloaded. This index makes the second grab impossible to record in the first place.
--
-- Deliberately NOT a constraint on "one in-flight grab per item". An upgrade has two releases in
-- flight for one item on purpose, and completeUpgrades() owns removing the old one, so that
-- constraint would break upgrades.
--
-- Partial on a non-empty hash: some indexers serve plain .torrent files with no info hash anywhere
-- on the page (BT.etree, Shana Project), and those rows would otherwise all collide on ''.
--
-- APPLY BETWEEN PHASES, NOT DURING ONE. The old app owns this schema until Phase 2 cuts over, and
-- migrations freeze inside a cutover window. Checked against a snapshot of the live database on
-- 2026-08-20: no existing rows violate it.
CREATE UNIQUE INDEX IF NOT EXISTS idx_grab_history_item_release
    ON grab_history(item_id, info_hash)
    WHERE info_hash <> '';
