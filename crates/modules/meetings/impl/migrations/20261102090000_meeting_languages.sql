-- meeting_languages: the languages of a meeting, filled when its insights are published (CC3
-- plan D13, PRD-03 section 7). A nullable column: a meeting not published yet has none.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.meeting ADD COLUMN languages text[];
