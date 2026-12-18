-- Rusty Jira SQLite Schema v6 (#149)
-- Which stored notifications are the user's own ("For you"), as opposed to ones only a saved
-- view or a favourite project brought in, so that each is trimmed to its own limit.

-- 1 when "For you" is among a notification's sources. A row written before this was found by
-- "For you" alone, hence the default.
ALTER TABLE notifications ADD COLUMN for_you INTEGER NOT NULL DEFAULT 1;
