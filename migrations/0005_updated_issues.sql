-- Rusty Jira SQLite Schema v5 (#33)
-- Which opened issues someone else has changed since, so that they can be highlighted.

-- From here on `seen_at` is when the issue last changed as of the user last opening it, by
-- Jira's clock. A row written before this holds when it was opened, by this device's clock.

-- The issue's `updated_at` when its changelog and comments were last looked at.
ALTER TABLE seen_issues ADD COLUMN checked_through TEXT;
-- When someone else last made a change that counts as an update, as far as has been looked.
ALTER TABLE seen_issues ADD COLUMN changed_at TEXT;
