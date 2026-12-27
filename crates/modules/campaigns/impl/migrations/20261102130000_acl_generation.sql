-- acl_generation: the campaign's access gets a generation, so the job that copies it onto the
-- tasks cannot lose a later change (review of PR 187). `acl_generation` rises with every change of
-- visibility or principals; `acl_propagated_generation` is the newest generation a propagation
-- finished for. Each change enqueues its own job (unique per generation), and a job runs until the
-- generation it propagated is the current one.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE campaigns.campaign
    ADD COLUMN acl_generation bigint NOT NULL DEFAULT 0,
    ADD COLUMN acl_propagated_generation bigint NOT NULL DEFAULT 0;
