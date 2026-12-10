-- Rusty Jira SQLite Schema v2 (#156)
-- The issues' capabilities were never read from Jira, and nothing used them.

ALTER TABLE issues DROP COLUMN capabilities_json;
