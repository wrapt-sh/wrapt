-- identity_fks: graph.link.created_by and graph.user_mention.user_id reference identity."user" (ADR-0009 D14).
-- Qualify every object with the crate's schema (graph.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';
ALTER TABLE graph.link ADD CONSTRAINT link_created_by_fkey FOREIGN KEY (created_by) REFERENCES identity."user"(id) NOT VALID;
ALTER TABLE graph.user_mention ADD CONSTRAINT user_mention_user_id_fkey FOREIGN KEY (user_id) REFERENCES identity."user"(id) NOT VALID;
