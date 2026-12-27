-- meeting_privacy: the owner-settable privacy of a meeting, apart from the rule decision
-- (CC2 plan D6, D11). Effective privacy is private when the rule decision is `import_private`
-- or `privacy` is `private`; `privacy_manual` records that the owner chose it (set in G5).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.meeting
    ADD COLUMN privacy text NOT NULL DEFAULT 'standard'
        CONSTRAINT meeting_privacy_check CHECK (privacy IN ('standard', 'private')),
    ADD COLUMN privacy_manual boolean NOT NULL DEFAULT false;
