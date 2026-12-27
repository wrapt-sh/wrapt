-- Volume seeder for performance research (fictional data only, `.example` domains).
--
-- Run it through seed-volume.sh (see the usage notes there); plain psql works too:
--   psql -U harness -d harness -v scale=1 -v dry=0 -v blobs=0 -f seed-volume.sql
--
-- Variables (all optional):
--   scale  multiplier for every volume (default 1; 0.01 is a quick smoke run)
--   dry    1 = roll back at the end (checks the script without keeping rows)
--   blobs  1 = also write ~1k opaque 100-500 KB notes.doc_snapshot blobs (NOT valid Yjs; storage/TOAST only)
--
-- Everything is set-based (generate_series + INSERT ... SELECT, no per-row loops) and runs in ONE
-- transaction: either all rows land or none.
--
-- Re-running: the script refuses to run twice on the same database (it looks for the marker user
-- `@perf-ada`). To seed again, start from a fresh, migrated database (`wrapt-server seed` data is fine).
--
-- What it writes (scale 1): ~50k tasks (+150k comments, ~100k graph links, labels, subscriptions),
-- 5k notes, 200 boards (~160k item_index rows), 10k companies, 30k people, 8k deals (+40k timeline items),
-- 3k meetings (+180k transcript segments), 2k threads (+~75k events), 20 paused loops with 500 runs,
-- 50k inbox items for Maya Lind, ~100k outbox events (already published) with matching activity and audit
-- rows, and the derived rows the modules write on create: graph.entity, graph.link, search.document,
-- search.entity_state, key sequences, child counters.
--
-- Gaps (cannot be built set-based in SQL): board/note collaborative documents (Yjs) are not generated,
-- so boards have item_index rows but no doc updates, and notes have a markdown projection but no doc
-- updates; opening them in the editor shows an empty document.

\set ON_ERROR_STOP on
\if :{?scale} \else \set scale 1 \endif
\if :{?dry} \else \set dry 0 \endif
\if :{?blobs} \else \set blobs 0 \endif

select exists (select 1 from identity."user" where handle = '@perf-ada') as seeded \gset
\if :seeded
  \echo 'seed-volume: already seeded (user @perf-ada exists); use a fresh database. Nothing done.'
  \quit
\endif

\timing off
begin;
set local synchronous_commit = off;
set local maintenance_work_mem = '512MB';
set local work_mem = '128MB';
set local jit = off;
select setseed(0.42);   -- reproducible shapes (ids still differ per run)

-- ===== helpers (session-local, vanish with the connection) =====================================
-- UUIDv7 with the given millisecond timestamp (random tail), so ids sort by created_at.
create function pg_temp.uuid7(ts timestamptz) returns uuid language sql volatile as $$
  select encode(
    set_bit(set_bit(
      overlay(uuid_send(gen_random_uuid()) placing substring(int8send(floor(extract(epoch from ts) * 1000)::bigint) from 3) from 1 for 6),
      52, 1), 53, 1), 'hex')::uuid $$;

create function pg_temp.pick(a text[]) returns text language sql volatile as $$
  select a[1 + floor(random() * array_length(a, 1))::int] $$;
-- Skewed pick: exponent > 1 favours the first elements.
create function pg_temp.pickw(a text[], expo float8) returns text language sql volatile as $$
  select a[1 + floor(power(random(), expo) * array_length(a, 1))::int] $$;

-- ===== configuration, users, vocabulary =========================================================
create temp table p_cfg as
select
  :scale::numeric                                  as scale,
  greatest(1, round(50000  * :scale))::int         as tasks,
  greatest(1, round(150000 * :scale))::int         as comments,
  greatest(1, round(5000   * :scale))::int         as notes,
  greatest(1, round(200    * :scale))::int         as boards,
  greatest(1, round(10000  * :scale))::int         as companies,
  greatest(1, round(30000  * :scale))::int         as people,
  greatest(1, round(8000   * :scale))::int         as deals,
  greatest(1, round(3000   * :scale))::int         as meetings,
  greatest(1, round(2000   * :scale))::int         as threads,
  greatest(1, round(500    * :scale))::int         as runs,
  greatest(1, round(50000  * :scale))::int         as inbox,
  greatest(1, round(2000   * :scale))::int         as pending,
  '0192f000-0000-7000-8000-00000000d001'::uuid     as maya,
  '0192f000-0000-7000-8000-00000000d002'::uuid     as tom,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'T')  as b_t,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'N')  as b_n,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'B')  as b_b,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'C')  as b_c,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'D')  as b_d,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'P')  as b_p,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'M')  as b_m,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'TH') as b_th,
  (select coalesce(max(number), 0) from graph.entity where prefix = 'L')  as b_l,
  array['Ada','Bruno','Chiara','Dmitri','Elena','Farid','Greta','Hugo','Ingrid','Jonas','Kira','Leo','Mina','Nils','Olga','Pavel','Quinn','Rosa','Stefan','Talia','Umar','Vera','Wim','Xenia','Yusuf','Zoe','Anton','Beatrix','Callum','Daria','Emil','Fiona','Gideon','Hana','Isaac','Jana','Kofi','Lena','Marek','Noor'] as firsts,
  array['Lindqvist','Okafor','Marsh','Petrov','Alvarez','Nakamura','Hartmann','Oduya','Bergstrom','Costa','Dubois','Eriksen','Fischer','Gallo','Haugen','Ivanova','Jansen','Kowalski','Larsen','Moreau','Novak','Ortiz','Pereira','Quist','Rossi','Santos','Tanaka','Ulrich','Varga','Weiss','Yilmaz','Zielinski','Abbott','Brandt','Crane','Dalton','Everett','Frost','Gray','Holm'] as lasts;

-- 20 volume users (fictional); Maya Lind and Tom Becker already exist from `wrapt-server seed`.
create temp table p_user as
select i, pg_temp.uuid7(now() - interval '600 days') as id,
       (select firsts[i] from p_cfg) as first_name, (select lasts[i] from p_cfg) as last_name
from generate_series(1, 20) i;
-- `@perf-ada` is the idempotency marker.
insert into identity."user" (id, email, handle, display_name, timezone, role, status, created_at, updated_at)
select id, lower(first_name || '.' || last_name) || '@wrapt.example',
       case when i = 1 then '@perf-ada' else '@perf-' || lower(first_name) end,
       first_name || ' ' || last_name, 'UTC', 'member', 'active',
       now() - interval '600 days', now() - interval '600 days'
from p_user;

-- All users, Maya first (40%), Tom second (25%), the rest share 35%.
create temp table p_users as select array_agg(id order by ord) as ids from (
  select 1 ord, maya id from p_cfg union all select 2, tom from p_cfg
  union all select 2 + i, id from p_user) u;
create function pg_temp.pick_user(r float8) returns uuid language sql stable as $$
  select (select ids from p_users)[case when r < 0.40 then 1 when r < 0.65 then 2
                                        else 3 + floor((r - 0.65) / 0.35 * 20)::int end] $$;

-- A corpus of fictional sentences to slice realistic-looking bodies from (runs of consecutive sentences).
create temp table p_vocab as select array['the','a','checkout','billing','customer','pilot','trial','export','board','import','search','ranking','funnel','signup','onboarding','pricing','plan','invoice','webhook','retry','cache','latency','review','release','sprint','demo','feedback','segment','cohort','metric','dashboard','alert','owner','deadline','budget','forecast','contract','renewal','usage','seat','workspace','permission','access','audit','token','agent','thread','prompt','model','sandbox','repository','branch','merge','deploy','rollback','incident','postmortem','roadmap','priority','blocker','dependency','estimate','scope','risk','mitigation','decision','proposal','experiment','variant','hypothesis','result','sample','significance','campaign','email','landing','copy','design','mockup','layout','mobile','accessibility','translation','support','ticket','escalation','survey','interview','notes','summary','action','follow-up','owner','status','update','draft','final','approve','reject','blocked','shipped','Harbor','Northwind','Kestrel','Juniper'] as w;
create temp table p_sent (id int primary key, s text not null);
insert into p_sent
select g, initcap(substr(x, 1, 1)) || substr(x, 2) || '.'
from generate_series(1, 20000) g
cross join lateral (select string_agg((select w from p_vocab)[1 + floor(random() * 105)::int], ' ') as x
                    from generate_series(1, 7 + g % 6) k) q;
analyze p_sent;
-- len is approximate (about 60 characters per sentence)
create function pg_temp.snip(len int) returns text language sql volatile as $$
  select string_agg(s, ' ' order by id) from p_sent,
    (select 1 + floor(random() * (20000 - greatest(1, len / 60)))::int as a) r
  where id >= r.a and id < r.a + greatest(1, len / 60) $$;

create function pg_temp.title() returns text language sql volatile as $$
  select pg_temp.pick(array['Fix','Add','Update','Remove','Investigate','Refactor','Draft','Review','Plan','Ship','Migrate','Document','Prototype','Audit','Align','Test','Measure','Clean up'])
   || ' ' || pg_temp.pick(array['checkout flow','billing export','onboarding email','pricing page','search ranking','inbox filters','board export','webhook retries','sign-up funnel','trial emails','dashboard tiles','meeting digest','CRM import','release notes','cache warmup','rate limits','access review','landing copy','A/B test setup','retention report','notification settings','transcript viewer','thread console','loop schedule','metric catalog'])
   || pg_temp.pick(array['',' for the Harbor preview',' before the Friday demo',' after pilot feedback',' for the Northwind pilot',' in the admin area',' on mobile',' for EU customers',' with fresh data',' (phase 2)','']) $$;

-- ===== tasks ====================================================================================
create temp table p_label as
select i, pg_temp.uuid7(now() - interval '560 days') as id, name,
       (array['#5e6ad2','#26b5ce','#f2c94c','#eb5757','#4cb782','#bb87fc','#f2994a','#6b6f76'])[1 + i % 8] as color
from unnest(array['bug','feature','polish','tech-debt','docs','customer','pilot','growth','pricing','billing','search','mobile','security','privacy','perf','a11y','copy','design','infra','ci','data','analytics','email','onboarding','retention','enterprise','api','mcp','agents','threads','boards','crm','meetings','notes','loops','revenue','experiment','ops','legal','research']) with ordinality as l(name, i);
insert into tasks.label (id, name, color, created_at, created_by)
select id, name, color, now() - interval '560 days', (select maya from p_cfg) from p_label;
create temp table p_labels as select array_agg(id order by i) as ids from p_label;

create temp table p_task0 as
select g, now() - interval '540 days' * power(random(), 1.4) as ts,
       random() as r_status, random() as r_pri, random() as r_asg, random() as r_par, random() as r_desc,
       random() as r_rst, random() as r_due, random() as r_chan, random() as r_end, random() as r_start,
       random() as r_cr, random() as r_as, random() as r_arch, random() as r_del, random() as r_perm
from generate_series(1, (select tasks from p_cfg)) g;

create temp table p_task as
select n, id, num, created_at, creator, assignee, type_key, status, priority, title, restricted, origin, due_date, descr, custom, r_par,
  case when status = 'done' then least(now(), created_at + interval '60 days' * r_end + interval '1 hour') end as completed_at,
  case when status = 'canceled' then least(now(), created_at + interval '20 days' * r_end + interval '1 hour') end as canceled_at,
  case when status in ('in_progress','in_review','done') then least(now(), created_at + interval '3 days' * r_start) end as started_at,
  case when status = 'canceled' then (array['wont_do','duplicate','obsolete','superseded','stale'])[1 + floor(r_end * 5)::int] end as cancel_reason,
  (status in ('done','canceled') and r_arch < 0.06) as archived,
  (r_del < 0.01) as deleted
from (
  select row_number() over (order by ts)::int as n,
         pg_temp.uuid7(ts) as id,
         (select b_t from p_cfg) + row_number() over (order by ts) as num,
         ts as created_at,
         pg_temp.pick_user(r_cr) as creator,
         case when r_asg < 0.78 then pg_temp.pick_user(r_as) end as assignee,
         (array['dev','dev','dev','dev','ab','sales','mkt','infra','harness','harness'])[1 + floor(r_rst * 10)::int] as type_key,
         case when r_status < 0.20 then 'backlog' when r_status < 0.40 then 'todo' when r_status < 0.50 then 'in_progress'
              when r_status < 0.55 then 'in_review' when r_status < 0.90 then 'done' when r_status < 0.97 then 'canceled'
              else 'suggested' end as status,
         case when r_pri < 0.35 then 0 when r_pri < 0.50 then 1 when r_pri < 0.75 then 2 when r_pri < 0.92 then 3 else 4 end as priority,
         pg_temp.title() as title,
         (r_perm < 0.03) as restricted,
         case when r_chan < 0.6 then 'ui' when r_chan < 0.7 then 'api' when r_chan < 0.8 then 'mcp' when r_chan < 0.88 then 'cli' when r_chan < 0.95 then 'integration' else 'import' end as origin,
         case when r_due < 0.30 then (current_date + ((r_due / 0.30) * 180 - 90)::int) end as due_date,
         case when r_desc < 0.15 then ''
              else E'## Problem\n\n' || pg_temp.snip(case when r_desc < 0.80 then 200 + (random() * 500)::int when r_desc < 0.97 then 1200 + (random() * 1500)::int else 6000 + (random() * 14000)::int end)
                   || E'\n\n## Proposal\n\n' || pg_temp.snip(100 + (random() * 300)::int) || E'\n' end as descr,
         case when r_end < 0.2 then jsonb_build_object('estimate', 1 + floor(r_end * 25)::int) else '{}'::jsonb end as custom,
         r_par, r_end, r_start, r_arch, r_del
  from p_task0
) t;
-- parent (an older task) for about 25% of tasks beyond the first 10
alter table p_task add column parent_id uuid;
create unique index on p_task (n);
update p_task c set parent_id = p.id from p_task p
 where c.n > 10 and c.r_par < 0.25 and p.n = 1 + floor(c.r_par * 4 * (c.n - 1))::int and p.n < c.n;
create temp table p_trank as select n, row_number() over (order by random()) as rk from p_task;
create unique index on p_trank (n);
analyze p_task; analyze p_trank;

insert into graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, acl_principals, state, created_at, updated_at)
select id, 'T', num, 'tasks', 'task', title, status,
       case when restricted then 'restricted' else 'org' end,
       case when restricted then (case when creator = maya then array[maya] else array[maya, creator] end) else '{}' end,
       case when deleted then 'deleted' when archived then 'archived' else 'active' end,
       created_at, greatest(created_at, coalesce(completed_at, canceled_at, started_at, created_at))
from p_task, p_cfg;

insert into tasks.task (id, number, version, visibility, acl_principals, custom, created_at, updated_at, created_by, updated_by,
                        created_via, updated_via, archived_at, deleted_at, type_key, title, description_md, status, priority,
                        assignee_id, parent_id, rank, due_date, origin_channel, started_at, completed_at, canceled_at, cancel_reason)
select t.id, t.num, 1, case when t.restricted then 'restricted' else 'org' end,
       case when t.restricted then (case when t.creator = c.maya then array[c.maya] else array[c.maya, t.creator] end) else '{}' end,
       t.custom, t.created_at, greatest(t.created_at, coalesce(t.completed_at, t.canceled_at, t.started_at, t.created_at)),
       t.creator, t.creator,
       jsonb_build_object('type','user','user_id',t.creator), jsonb_build_object('type','user','user_id',t.creator),
       case when t.archived then greatest(t.created_at, coalesce(t.completed_at, t.canceled_at)) end,
       case when t.deleted then greatest(t.created_at, coalesce(t.completed_at, t.canceled_at, t.created_at)) + interval '1 day' end,
       t.type_key, t.title, t.descr, t.status, t.priority, t.assignee, t.parent_id,
       'a' || lpad(to_hex(r.rk), 8, '0'),
       t.due_date, t.origin, t.started_at, t.completed_at, t.canceled_at, t.cancel_reason
from p_task t join p_trank r using (n), p_cfg c;

-- labels: 30% none, otherwise 1-5, favouring the first labels
insert into tasks.task_label (task_id, label_id)
select task_id, label_id from (
  select t.id as task_id, (select ids from p_labels)[1 + floor(power(random(), 1.5) * 40)::int] as label_id
  -- the count k is a select-list expression of the outer row, so random() runs once per task
  -- (a lateral series with a constant argument would be evaluated once for the whole query)
  from (select id, case when random() < 0.30 then 0 else 1 + floor(power(random(), 2) * 5)::int end as k from p_task) t
  cross join lateral generate_series(1, t.k) i
) x group by 1, 2;

-- subscriptions: creator and assignee
insert into tasks.subscription (task_id, user_id, reason, created_at)
select id, creator, 'creator', created_at from p_task
union all
select id, assignee, 'assignee', created_at from p_task where assignee is not null and assignee <> creator;

-- ===== task comments (skewed: a few tasks collect hundreds) =====================================
create temp table p_comment as
select row_number() over (order by ca)::int as n, id, task_id, task_n, ref, ca as created_at, author,
       case when row_number() over (partition by task_n order by ca) > 1 and r_reply < 0.18
            then first_value(id) over (partition by task_n order by ca) end as parent_id,
       body, (r_res < 0.12) as resolved
from (
  select t.id as task_id, t.n as task_n, 'T-' || t.num as ref,
         least(now(), t.created_at + interval '90 days' * random() + interval '1 minute') as ca,
         pg_temp.pick_user(random()) as author, random() as r_reply, random() as r_res,
         pg_temp.snip(60 + (random() * 440)::int) as body
  from (select 1 + floor(power(random(), 3) * (select tasks from p_cfg))::int as task_n
        from generate_series(1, (select comments from p_cfg))) pick
  join p_task t on t.n = pick.task_n
) q
cross join lateral (select pg_temp.uuid7(q.ca) as id) i;
create unique index on p_comment (id);
analyze p_comment;
insert into shell.comment (id, subject_id, subject_ref, parent_id, body_md, author_user_id, author_via, version, created_at, resolved_at, resolved_by)
select id, task_id, ref, parent_id, body, author, jsonb_build_object('type','user','user_id',author), 1, created_at,
       case when resolved and parent_id is null then created_at + interval '2 days' end,
       case when resolved and parent_id is null then author end
from p_comment;

-- ===== notes ====================================================================================
create temp table p_note0 as
select g, now() - interval '540 days' * power(random(), 1.3) as ts, random() as r_par, random() as r_big, random() as r_icon, random() as r_cr
from generate_series(1, (select notes from p_cfg)) g;
create temp table p_note as
select n, id, num, created_at, creator, title, icon, body, space_id,
       case when n > 8 and r_par < 0.20 then n - 4 * (1 + floor(r_par / 0.20 * ((n - 1) / 4))::int) end as parent_n
from (
  select row_number() over (order by ts)::int as n, pg_temp.uuid7(ts) as id,
         (select b_n from p_cfg) + row_number() over (order by ts) as num, ts as created_at,
         pg_temp.pick_user(r_cr) as creator, pg_temp.title() as title,
         case when r_icon < 0.5 then (array['📝','🧭','📊','🛠️','💡','📌','🚀','🔍'])[1 + floor(r_icon * 16)::int % 8] end as icon,
         pg_temp.snip(case when r_big < 0.75 then 300 + (random() * 900)::int when r_big < 0.95 then 3000 + (random() * 6000)::int else 20000 + (random() * 60000)::int end) as body,
         (select array_agg(id order by name) from notes.space where kind = 'workspace')[1 + (row_number() over (order by ts) - 1)::int % 4] as space_id,
         r_par
  from p_note0
) x;
create unique index on p_note (n);
analyze p_note;
insert into graph.entity (id, prefix, number, module, entity_type, title, visibility, state, created_at, updated_at)
select id, 'N', num, 'notes', 'note', title, 'org', 'active', created_at, created_at from p_note;
insert into notes.note (id, number, version, visibility, space_id, parent_id, rank, title, icon, owner_id, created_at, created_by, created_via, updated_at, updated_by, updated_via)
select n1.id, n1.num, 1, 'org', n1.space_id, p.id, 'a' || lpad(to_hex(n1.n), 8, '0'), n1.title, n1.icon, n1.creator,
       n1.created_at, n1.creator, jsonb_build_object('type','user','user_id',n1.creator),
       n1.created_at, n1.creator, jsonb_build_object('type','user','user_id',n1.creator)
from p_note n1 left join p_note p on p.n = n1.parent_n;
insert into notes.projection (note_id, doc_seq, markdown, doc_json, plain_text, outline, block_index, refs, sections, size_bytes, projected_at)
select id, 0, '# ' || title || E'\n\n' || body,
       jsonb_build_object('type','doc','content', jsonb_build_array(
         jsonb_build_object('type','heading','attrs',jsonb_build_object('id',substr(md5(id::text),1,10)),'content',jsonb_build_array(jsonb_build_object('type','text','text',title))),
         jsonb_build_object('type','paragraph','attrs',jsonb_build_object('id',substr(md5(id::text),11,10)),'content',jsonb_build_array(jsonb_build_object('type','text','text',body))))),
       title || E'\n' || body,
       jsonb_build_array(jsonb_build_object('id',substr(md5(id::text),1,10),'text',title,'level',1)),
       jsonb_build_array(jsonb_build_object('id',substr(md5(id::text),1,10),'key','p:0','path',jsonb_build_array(0),'type','heading','text_hash',substr(md5(title),1,16)),
                         jsonb_build_object('id',substr(md5(id::text),11,10),'key','p:1','path',jsonb_build_array(1),'type','paragraph','text_hash',substr(md5(body),1,16))),
       '{"handles": [], "entity_refs": []}',
       jsonb_build_array(jsonb_build_object('text', title || E'\n' || body, 'heading', title, 'anchor_id', substr(md5(id::text),1,10))),
       octet_length(body) + octet_length(title) + 2, created_at
from p_note;

\if :blobs
  -- Opaque, incompressible-ish blobs (NOT valid Yjs): only useful for storage / TOAST experiments.
  insert into notes.doc_snapshot (note_id, upto_seq, state, state_vector, created_at)
  select id, 0, (select decode(string_agg(md5(random()::text || i), ''), 'hex') from generate_series(1, 6000 + (random() * 24000)::int) i), '\x00'::bytea, created_at
  from p_note where n % 5 = 0;
\endif

-- ===== boards (items live in index rows only; see Gaps) =========================================
create temp table p_board as
select n, id, num, created_at, owner, title, items, restricted from (
  select row_number() over (order by ts)::int as n, pg_temp.uuid7(ts) as id,
         (select b_b from p_cfg) + row_number() over (order by ts) as num, ts as created_at,
         pg_temp.pick_user(random()) as owner,
         pg_temp.pick(array['Sprint retro','Roadmap map','Customer journey','Launch plan','Experiment canvas','Pilot feedback wall','Architecture sketch','Quarter planning','Onboarding flow','Pricing brainstorm']) || ' ' || g as title,
         case when g <= greatest(1, (select boards from p_cfg) / 20) then 5000 else 200 + floor(random() * 800)::int end as items,
         (random() < 0.15) as restricted
  from (select g, now() - interval '400 days' * random() as ts from generate_series(1, (select boards from p_cfg)) g) s
) x;
create unique index on p_board (n);
insert into graph.entity (id, prefix, number, module, entity_type, title, visibility, acl_principals, state, created_at, updated_at)
select id, 'B', num, 'boards', 'board', title, case when restricted then 'restricted' else 'org' end,
       case when owner = maya then array[maya] else array[owner, maya] end, 'active', created_at, created_at
from p_board, p_cfg;
insert into boards.board (id, number, title, description, owner_id, visibility, acl_principals, org_role, agent_policy, item_count,
                          created_at, created_by, created_via, updated_at, updated_by, updated_via)
select id, num, title, 'Fictional board used for volume testing.', owner, case when restricted then 'restricted' else 'org' end,
       case when owner = maya then array[maya] else array[owner, maya] end, 'editor', 'direct', items,
       created_at, owner, jsonb_build_object('type','user','user_id',owner), created_at, owner, jsonb_build_object('type','user','user_id',owner)
from p_board, p_cfg;
insert into boards.board_member (board_id, principal, role, created_at, created_by)
select id, owner, 'owner', created_at, owner from p_board
union all
select id, maya, 'editor', created_at, owner from p_board, p_cfg where owner <> maya;
insert into boards.item_index (board_id, item_id, type, text, ref, bbox_x, bbox_y, bbox_w, bbox_h, updated_at)
select b.id,
       substr(translate(encode(decode(md5(b.id::text || i::text), 'hex'), 'base64'), '+/', '-_'), 1, 12),
       (array['sticky','sticky','sticky','sticky','sticky','sticky','text','shape','card','card','connector','image'])[1 + floor(random() * 12)::int],
       pg_temp.snip(8 + (random() * 60)::int),
       case when random() < 0.04 then 'T-' || ((select b_t from p_cfg) + 1 + floor(random() * (select tasks from p_cfg))::int) end,
       (i % 80) * 190 + floor(random() * 40), (i / 80) * 170 + floor(random() * 40), 160, 140, b.created_at + interval '1 hour'
from p_board b cross join lateral generate_series(1, b.items) i;

-- ===== CRM ======================================================================================
create temp table p_company as
select n, id, num, created_at, name, slug, domain, owner, relationship, origin from (
  select row_number() over (order by ts)::int as n, pg_temp.uuid7(ts) as id,
         (select b_c from p_cfg) + row_number() over (order by ts) as num, ts as created_at,
         pg_temp.pick(array['Acme','Borealis','Cobalt','Driftwood','Evergreen','Fjord','Granite','Halcyon','Ironwood','Juniper','Kestrel','Lumen','Meridian','Northwind','Orchid','Pinnacle','Quarry','Redwood','Summit','Tidewater','Umbra','Vantage','Willow','Yarrow','Zephyr']) || ' ' ||
         pg_temp.pick(array['Robotics','Labs','Systems','Analytics','Logistics','Health','Capital','Media','Software','Energy','Foods','Mobility','Works','Networks','Studio']) as name,
         pg_temp.pick(array['acme','borealis','cobalt','driftwood','evergreen','fjord','granite','halcyon','ironwood','juniper']) || g as slug,
         lower(pg_temp.pick(array['acme','borealis','cobalt','driftwood','evergreen','fjord','granite','halcyon','ironwood','juniper'])) || g || '.example' as domain,
         pg_temp.pick_user(random()) as owner,
         (array['prospect','prospect','prospect','prospect','prospect','customer','customer','partner','vendor','investor','other'])[1 + floor(random() * 11)::int] as relationship,
         (array['manual','manual','import','import','meeting','web_form'])[1 + floor(random() * 6)::int] as origin
  from (select g, now() - interval '540 days' * power(random(), 1.2) as ts from generate_series(1, (select companies from p_cfg)) g) s
) x;
create unique index on p_company (n);
insert into graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, state, created_at, updated_at)
select id, 'C', num, 'crm', 'company', name, 'active', 'org', 'active', created_at, created_at from p_company;
insert into crm.company (id, number, created_at, updated_at, created_by, updated_by, created_via, updated_via, name, status, owner_id, website, source, origin, relationship, custom)
select id, num, created_at, created_at, owner, owner, jsonb_build_object('type','user','user_id',owner), jsonb_build_object('type','user','user_id',owner),
       name, 'active', owner, 'https://www.' || domain, null, origin, relationship, '{}' from p_company;
insert into crm.company_domain (domain, company_id, is_primary, source, created_at)
select domain, id, true, 'website', created_at from p_company;
insert into crm.company_summary (company_id, last_activity_at, refreshed_at, product_health, mrr_cents, mrr_currency, seats, plan, billing_status, paying_since, customer_of)
select id, least(now(), created_at + interval '200 days' * random()), now(),
       case when relationship = 'customer' then (array['healthy','at_risk','dormant'])[1 + floor(random() * 3)::int] end,
       case when relationship = 'customer' then 5000 + floor(random() * 200000)::int end,
       case when relationship = 'customer' then 'USD' end,
       case when relationship = 'customer' then 1 + floor(random() * 80)::int end,
       case when relationship = 'customer' then (array['starter','team','business'])[1 + floor(random() * 3)::int] end,
       case when relationship = 'customer' then 'paying' end,
       case when relationship = 'customer' then (created_at + interval '30 days')::date end, '[]'
from p_company;

create temp table p_deal as
select c.n, pg_temp.uuid7(c.created_at + interval '1 day') as id, (select b_d from p_cfg) + c.n as num,
       c.created_at + interval '1 day' as created_at, c.id as company_id, c.name, c.owner,
       s.id as stage_id, s.key as stage_key, s.kind as stage_kind,
       row_number() over (partition by s.id order by c.n) as rk
from (select pc.*, floor(power(random(), 0.9) * 6)::int as si from p_company pc where pc.n <= (select deals from p_cfg)) c
-- c.si is drawn per company and referenced by the lateral subquery, so every deal gets its own stage
cross join lateral (select id, key, kind from crm.stage where pipeline_id = '019a1000-0000-7000-8000-000000000001'
                    order by position offset c.si limit 1) s;
create unique index on p_deal (n);
insert into graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, state, created_at, updated_at)
select id, 'D', num, 'crm', 'deal', name, stage_key, 'org', 'active', created_at, created_at from p_deal;
insert into crm.deal (id, number, created_at, updated_at, created_by, updated_by, created_via, updated_via, company_id, pipeline_id, stage_id, rank,
                      status, owner_id, source, value_cents, value_is_manual, stage_entered_at, closed_at, lost_reason, custom)
select id, num, created_at, created_at + interval '5 days', owner, owner, jsonb_build_object('type','user','user_id',owner), jsonb_build_object('type','user','user_id',owner),
       company_id, '019a1000-0000-7000-8000-000000000001', stage_id, 'a' || lpad(to_hex(rk), 8, '0'),
       case stage_kind when 'won' then 'won' when 'lost' then 'lost' else 'open' end, owner, 'manual',
       1000 * (1 + floor(random() * 500))::int, false, created_at + interval '3 days',
       case when stage_kind in ('won','lost') then least(now(), created_at + interval '30 days') end,
       case when stage_kind = 'lost' then 'No budget' end, '{}'
from p_deal;

create temp table p_person as
select n, id, num, created_at, full_name, email, company_id, company_n, title, owner,
       (row_number() over (partition by company_n order by n) = 1) as primary_contact
from (
  select row_number() over (order by ts)::int as n, pg_temp.uuid7(ts) as id,
         (select b_p from p_cfg) + row_number() over (order by ts) as num, ts as created_at,
         f || ' ' || l as full_name,
         lower(f || '.' || l) || row_number() over (order by ts) || '@' || c.domain as email,
         c.id as company_id, c.n as company_n,
         pg_temp.pick(array['Head of Engineering','CTO','Product Manager','Founder','VP Sales','Operations Lead','Data Analyst','Designer','CEO','Support Lead']) as title,
         pg_temp.pick_user(random()) as owner
  from (select now() - interval '520 days' * power(random(), 1.2) as ts,
               (select firsts from p_cfg)[1 + floor(random() * 40)::int] as f,
               (select lasts from p_cfg)[1 + floor(random() * 40)::int] as l,
               1 + floor(random() * (select companies from p_cfg))::int as cn
        from generate_series(1, (select people from p_cfg))) s
  join p_company c on c.n = s.cn
) x;
create unique index on p_person (n);
insert into graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, state, created_at, updated_at)
select id, 'P', num, 'crm', 'person', full_name, 'active', 'org', 'active', created_at, created_at from p_person;
insert into crm.person (id, number, created_at, updated_at, created_by, updated_by, created_via, updated_via, full_name, title, status, origin, custom)
select id, num, created_at, created_at, owner, owner, jsonb_build_object('type','user','user_id',owner), jsonb_build_object('type','user','user_id',owner),
       full_name, title, 'active', 'manual', '{}' from p_person;
insert into crm.person_email (email, match_key, person_id, is_primary, source, created_at)
select email, email, id, true, 'manual', created_at from p_person;
insert into crm.affiliation (person_id, company_id, title, is_current, is_primary_contact, source, created_at)
select id, company_id, title, true, primary_contact, 'manual', created_at from p_person;

-- deal timeline: about 5 items per deal
insert into crm.timeline_item (id, company_id, deal_id, occurred_at, kind, source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at)
select pg_temp.uuid7(r.oc), d.company_id, d.id, r.oc,
       k.kind, k.module, 'D-' || d.num, 'D-' || d.num, d.id, 'perf:' || d.id || ':' || i,
       jsonb_build_object('title', k.title), r.oc
from (select pd.*, 1 + floor(power(random(), 1.5) * 9)::int as k from p_deal pd) d
cross join lateral generate_series(1, d.k) i
cross join lateral (select least(now(), d.created_at + interval '120 days' * random()) as oc, 1 + floor(random() * 5)::int as ki) r
cross join lateral (select (array['meeting.held','task.created','deal.stage_changed','note.mentioned','email.logged'])[r.ki] as kind,
                           (array['meetings','tasks','crm','notes','crm'])[r.ki] as module,
                           (array['Customer call','Follow-up task created','Moved to next stage','Mentioned in a note','Email logged'])[r.ki] as title) k;


-- ===== meetings, transcripts ====================================================================
create temp table p_meeting as
select row_number() over (order by ts)::int as n, pg_temp.uuid7(ts) as id,
       (select b_m from p_cfg) + row_number() over (order by ts) as num, ts as started_at,
       pg_temp.pick_user(random()) as owner, title, kind, category,
       pg_temp.uuid7(ts) as capture_id, pg_temp.uuid7(ts) as transcript_id, segs
from (
  select g, now() - interval '500 days' * power(random(), 1.2) as ts,
         pg_temp.pick(array['Weekly sync','Pilot check-in','Roadmap review','Customer call','Growth sync','Sprint planning','Design critique','Pricing discussion','Onboarding walkthrough','Incident review']) || ' ' || g as title,
         case when random() < 0.45 then 'external' else 'internal' end as kind,
         (array['team','customer','prospect','one_on_one','partner','company_wide'])[1 + floor(random() * 6)::int] as category,
         20 + floor(power(random(), 2) * 100)::int as segs
  from generate_series(1, (select meetings from p_cfg)) g
) x;
create unique index on p_meeting (n);
insert into graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, state, created_at, updated_at)
select id, 'M', num, 'meetings', 'meeting', title, 'imported', 'org', 'active', started_at, started_at from p_meeting;
insert into meetings.meeting (id, number, created_at, updated_at, created_by, updated_by, created_via, updated_via, title, source_event_id,
                              platform, scheduled_start, scheduled_end, actual_start, actual_end, organiser_email, owner_user_id, hosted_by_us,
                              kind, category, record_decision, status, held_at, held_evidence, created_from, insights_state, privacy)
select id, num, started_at, started_at + interval '2 hours', owner, owner, jsonb_build_object('type','user','user_id',owner), jsonb_build_object('type','user','user_id',owner),
       title, 'evt_perf_' || n, (array['meet','zoom','other'])[1 + n % 3], started_at, started_at + interval '45 minutes',
       started_at + interval '10 seconds', started_at + interval '40 minutes', 'maya@wrapt.example', owner, true,
       kind, category, 'import', 'imported', started_at + interval '10 seconds', 'capture', 'granola', 'done', 'standard'
from p_meeting;
insert into meetings.capture (id, meeting_id, provider, provider_ref, owner_email, owner_user_id, note_created_at, note_updated_at, status, summary_md, web_url, created_at, updated_at)
select capture_id, id, 'granola', 'not_perf_' || n, 'maya@wrapt.example', owner, started_at, started_at + interval '45 minutes', 'imported',
       '## ' || title || E'\n\n' || pg_temp.snip(300 + (random() * 900)::int), 'https://notes.granola.example/d/not_perf_' || n, started_at, started_at
from p_meeting;
update meetings.meeting m set primary_capture_id = p.capture_id from p_meeting p where m.id = p.id;
insert into meetings.transcript (id, meeting_id, capture_id, version, provider, content_hash, started_at, is_current, created_at)
select transcript_id, id, capture_id, 1, 'granola', encode(sha256(convert_to(id::text, 'utf8')), 'hex'), started_at + interval '10 seconds', true, started_at from p_meeting;
create temp table p_speaker as
select pg_temp.uuid7(m.started_at) as id, m.transcript_id, s.label, s.sp_i from p_meeting m cross join (values (1, 'Speaker 1'), (2, 'Speaker 2')) s(sp_i, label);
insert into meetings.transcript_speaker (id, transcript_id, label, rule) select id, transcript_id, label, 'label' from p_speaker;
insert into meetings.transcript_segment (transcript_id, seq, speaker_id, start_ms, end_ms, text, rule)
select m.transcript_id, i, sp.id, (i - 1) * 9000, (i - 1) * 9000 + 4000 + (random() * 4000)::int, pg_temp.snip(40 + (random() * 200)::int), 'label'
from p_meeting m cross join lateral generate_series(1, m.segs) i
join p_speaker sp on sp.transcript_id = m.transcript_id and sp.sp_i = 1 + (i % 2);
insert into meetings.participant (id, meeting_id, display_name, email, user_id, internal, role, response, attended, is_room)
select pg_temp.uuid7(m.started_at), m.id, v.name, v.email, v.uid, v.internal, v.role, 'accepted', true, false
from p_meeting m cross join lateral (values
  ('Maya Lind', 'maya@wrapt.example', (select maya from p_cfg), true, 'organiser'),
  ('Tom Becker', 'tom@wrapt.example', (select tom from p_cfg), true, 'invitee'),
  ('Guest ' || m.n, 'guest' || m.n || '@ext' || (m.n % 500) || '.example', null::uuid, false, 'attendee')) v(name, email, uid, internal, role);
insert into meetings.action_item (id, meeting_id, text, suggested_owner_user_id, owner_side, state, created_at, updated_at)
select pg_temp.uuid7(m.started_at), m.id, pg_temp.snip(40 + (random() * 80)::int), pg_temp.pick_user(random()), 'internal', 'suggested', m.started_at + interval '1 hour', m.started_at + interval '1 hour'
from p_meeting m cross join generate_series(1, 2);

-- ===== threads (finished only, so the running app does not try to drive them) ===================
create temp table p_thread as
select n, id, num, created_at, owner, title, status, agent, k, restricted from (
  select row_number() over (order by ts)::int as n, pg_temp.uuid7(ts) as id,
         (select b_th from p_cfg) + row_number() over (order by ts) as num, ts as created_at,
         pg_temp.pick_user(random()) as owner, pg_temp.title() as title,
         case when random() < 0.9 then 'done' else 'failed' end as status,
         case when random() < 0.7 then 'claude' else 'codex' end as agent,
         5 + floor(power(random(), 2) * 100)::int as k,
         (random() < 0.1) as restricted
  from (select now() - interval '300 days' * power(random(), 1.3) as ts from generate_series(1, (select threads from p_cfg))) s
) x;
create unique index on p_thread (n);
insert into graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, acl_principals, state, created_at, updated_at)
select id, 'TH', num, 'threads', 'thread', title, status, case when restricted then 'restricted' else 'org' end,
       case when restricted then (case when owner = maya then array[maya] else array[owner, maya] end) else '{}' end,
       'active', created_at, created_at + interval '1 hour'
from p_thread, p_cfg;
insert into threads.thread (id, number, visibility, acl_principals, created_at, updated_at, created_by, updated_by, created_via, updated_via, kind, title, goal,
                            owner_id, status, failure_class, failure_detail, agent, model, autonomy, driver, last_seq, last_activity_at, finished_at, result, queue_entered_at)
select id, num, case when restricted then 'restricted' else 'org' end, case when restricted then (case when owner = maya then array[maya] else array[owner, maya] end) else '{}' end,
       created_at, created_at + interval '1 hour', owner, owner, jsonb_build_object('type','user','user_id',owner), jsonb_build_object('type','user','user_id',owner),
       'interactive', title, pg_temp.snip(100 + (random() * 600)::int), owner, status,
       case when status = 'failed' then 'other' end, case when status = 'failed' then 'Fictional failure for volume testing' end,
       agent, case agent when 'claude' then 'claude-fable-5-1' else 'gpt-6-astra' end, 'ask', 'chat', k,
       created_at + interval '1 hour', created_at + interval '1 hour', case when status = 'done' then pg_temp.snip(200) end, created_at
from p_thread, p_cfg;
insert into threads.thread_member (thread_id, user_id, role, added_by, added_at)
select id, owner, 'owner', owner, created_at from p_thread;
insert into threads.event (thread_id, seq, at, generation, turn, origin, kind, actor, payload, event_id)
select t.id, i, t.created_at + i * interval '20 seconds', 0, 'turn-' || (i / 6),
       case when i % 7 = 1 then 'chat' else 'system' end,
       (array['message.user','message.agent','tool.call','tool.result','status.changed','message.agent','tool.call'])[1 + i % 7],
       jsonb_build_object('type', case when i % 7 = 1 then 'user' else 'agent' end),
       jsonb_build_object('text', pg_temp.snip(30 + (random() * 300)::int)),
       pg_temp.uuid7(t.created_at + i * interval '20 seconds')
from p_thread t cross join lateral generate_series(1, t.k) i;

-- ===== loops (paused so the scheduler leaves them alone) and runs ===============================
create temp table p_loop as
select i, pg_temp.uuid7(now() - interval '300 days') as id, pg_temp.uuid7(now() - interval '300 days') as version_id,
       (select b_l from p_cfg) + i as num, pg_temp.pick_user(random()) as owner,
       'Volume loop ' || i || ': ' || (array['digest','enrichment','posting','cleanup','triage'])[1 + i % 5] as name,
       ceil((select runs from p_cfg) / 20.0)::int as runs
from generate_series(1, 20) i;
insert into graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, state, created_at, updated_at)
select id, 'L', num, 'loops', 'loop', name, 'paused', 'org', 'active', now() - interval '300 days', now() - interval '300 days' from p_loop;
insert into loops.loop (id, number, created_at, updated_at, created_by, updated_by, created_via, updated_via, name, owner_id, status, paused_reason, paused_cause, paused_at)
select id, num, now() - interval '300 days', now() - interval '300 days', owner, owner, jsonb_build_object('type','user','user_id',owner), jsonb_build_object('type','user','user_id',owner),
       name, owner, 'paused', 'Paused: volume seed data', 'manual', now() - interval '300 days' from p_loop;
insert into loops.loop_version (id, loop_id, version, state, instructions, class, template, inputs, reads, writes, allowed_tools, policies, task_mode, outbound, output, limits,
                                concurrency, retry, alert_recipients, machine, skills, created_at, created_by, published_at, published_by)
select version_id, id, 1, 'published', 'Fictional volume loop.', 'workflow', 'weekly_digest@1', '{}', '{"internet": {"fetch": false, "search": false}, "integrations": []}',
       '{notes.create}', '{toolset:core}', '{"*": {"mode": "deny"}}', 'suggest', '[]', '{"policy": "direct"}',
       '{"proposals": 200, "iterations": 40, "tool_calls": 200, "task_creates": 20, "wall_clock_minutes": 10}', '{"mode": "skip_if_running"}',
       '{"max_retries": 3, "backoff_minutes": [1, 4, 15]}', '{}', 'null', '{}', now() - interval '300 days', owner, now() - interval '300 days', owner
from p_loop;
update loops.loop l set current_version_id = p.version_id from p_loop p where l.id = p.id;
create temp table p_run as
select pg_temp.uuid7(q) as id, l.id as loop_id, l.version_id, l.num as loop_num, k as number, q as queued_at, l.name, l.owner,
       case when r < 0.70 then 'succeeded' when r < 0.85 then 'needs_review' when r < 0.93 then 'failed' else 'skipped' end as status
from p_loop l cross join lateral generate_series(1, l.runs) k
cross join lateral (select now() - (l.runs - k) * interval '1 day' - interval '3 hours' as q, random() as r) z;
create unique index on p_run (id);
insert into graph.entity (id, prefix, parent_id, child_kind, child_number, module, entity_type, title, chip_state, visibility, state, created_at, updated_at)
select id, 'L', loop_id, 'run', number, 'loops', 'loop_run', 'Run ' || number, status, 'org', 'active', queued_at, queued_at from p_run;
insert into graph.child_counter (parent_id, child_kind, next) select loop_id, 'run', max(number) from p_run group by 1;
insert into loops.run (id, loop_id, loop_version_id, number, trigger_kind, trigger_key, mode, status, skip_reason, queued_at, started_at, finished_at, summary, result,
                       error_class, error_message, attempt, tool_calls, turns)
select id, loop_id, version_id, number, 'cron', 'cron:' || to_char(queued_at, 'YYYYMMDD"T"HH24MISS'), 'normal', status,
       case when status = 'skipped' then 'previous_run_active' end, queued_at,
       case when status <> 'skipped' then queued_at + interval '5 seconds' end,
       case when status <> 'skipped' then queued_at + interval '90 seconds' end,
       'Fictional run summary ' || number, '{}',
       case when status = 'failed' then 'executor_error' end, case when status = 'failed' then 'Fictional executor error' end, 1, 3, 2
from p_run;
insert into loops.run_event (run_id, seq, at, kind, payload)
select id, s.seq, queued_at + s.seq * interval '30 seconds', s.kind, '{}' from p_run
cross join (values (1, 'queued'), (2, 'started'), (3, 'finished')) s(seq, kind);
update loops.loop l set last_run_id = r.id, last_run_status = r.status, last_run_at = r.queued_at
from (select distinct on (loop_id) * from p_run order by loop_id, number desc) r where r.loop_id = l.id;

-- ===== graph links (derived rows the modules write next to the entities) =======================
create temp table p_link0 (from_id uuid, to_id uuid, kind text, source text, anchor_key text);
-- sub-tasks follow tasks.parent_id
insert into p_link0 select id, parent_id, 'subtask_of', 'fk:parent_id', '' from p_task where parent_id is not null;
-- task relations (also stored in tasks.relation)
create temp table p_rel as
select distinct on (kind, from_id, to_id) kind, from_id, to_id from (
  select k.kind, a.id as from_id, b.id as to_id
  from (values ('blocks', 8000), ('relates_to', 8000), ('duplicate_of', 2000)) k(kind, cnt)
  -- the pair is drawn in the select list of the series, one random pair per generated row
  cross join lateral (select 1 + floor(random() * (select tasks from p_cfg))::int as an, 1 + floor(random() * (select tasks from p_cfg))::int as bn
                      from generate_series(1, greatest(1, (k.cnt * (select scale from p_cfg))::int))) r
  join p_task a on a.n = r.an join p_task b on b.n = r.bn
  where a.id <> b.id) x;
insert into tasks.relation (id, kind, from_id, to_id, created_at, created_by)
select pg_temp.uuid7(now() - interval '100 days'), kind, from_id, to_id, now() - interval '100 days' * random(), (select maya from p_cfg) from p_rel;
insert into p_link0 select from_id, to_id, kind, 'user', '' from p_rel;
-- mentions in task descriptions: 70% tasks, 15% notes, 15% companies
insert into p_link0
select a.id, case when r.kn < 0.70 then b.id when r.kn < 0.85 then nt.id else co.id end, 'mentions', 'mention:description', ''
from (select 1 + floor(random() * (select tasks from p_cfg))::int as an, 1 + floor(random() * (select tasks from p_cfg))::int as bn,
             1 + floor(random() * (select notes from p_cfg))::int as nn, 1 + floor(random() * (select companies from p_cfg))::int as cn, random() as kn
      from generate_series(1, greatest(1, (30000 * (select scale from p_cfg))::int))) r
join p_task a on a.n = r.an join p_task b on b.n = r.bn join p_note nt on nt.n = r.nn join p_company co on co.n = r.cn
where a.id <> b.id;
-- tasks about companies; tasks created from meetings (anchored at a transcript time)
insert into p_link0
select a.id, co.id, 'about', 'user', '' from (select 1 + floor(random() * (select tasks from p_cfg))::int as an, 1 + floor(random() * (select companies from p_cfg))::int as cn
      from generate_series(1, greatest(1, (10000 * (select scale from p_cfg))::int))) r
join p_task a on a.n = r.an join p_company co on co.n = r.cn;
insert into p_link0
select a.id, m.id, 'created_from', 'system', 't:' || (r.ms * 1000)
from (select 1 + floor(random() * (select tasks from p_cfg))::int as an, 1 + floor(random() * (select meetings from p_cfg))::int as mn, floor(random() * 2400)::int as ms
      from generate_series(1, greatest(1, (3000 * (select scale from p_cfg))::int))) r
join p_task a on a.n = r.an join p_meeting m on m.n = r.mn;
-- CRM: person works at company, deal of company
insert into p_link0 select id, company_id, 'works_at', 'system', '' from p_person;
insert into p_link0 select id, company_id, 'deal_of', 'fk:company_id', '' from p_deal;
insert into graph.link (id, from_id, to_id, kind, source, anchor_key, created_by, created_via, created_at)
select pg_temp.uuid7(now() - interval '200 days'), from_id, to_id, kind, source, anchor_key, (select maya from p_cfg),
       jsonb_build_object('type','user','user_id',(select maya from p_cfg)), now() - interval '200 days' * random()
from (select distinct on (from_id, to_id, kind, source, anchor_key) * from p_link0 where from_id <> to_id) d;

-- ===== activity feed sources: one created-event per entity (outbox, activity, audit) ============
create temp table p_event as
select pg_temp.uuid7(ts) as id, ts, type, module, ref, subject_id, actor, title, payload, facets, principals
from (
  select created_at as ts, 'tasks.task.created' as type, 'tasks' as module, 'T-' || num as ref, id as subject_id, creator as actor, title,
         jsonb_build_object('title', title, 'number', num, 'status', status, 'type', type_key, 'priority', priority) as payload,
         jsonb_build_object('type', type_key, 'status', status, 'assignee_id', assignee) as facets,
         case when restricted then (case when creator = (select maya from p_cfg) then array[(select maya from p_cfg)] else array[(select maya from p_cfg), creator] end) else '{}'::uuid[] end as principals
  from p_task
  union all select created_at, 'notes.note.created', 'notes', 'N-' || num, id, creator, title, jsonb_build_object('title', title, 'number', num), '{}', '{}' from p_note
  union all select created_at, 'boards.board.created', 'boards', 'B-' || num, id, owner, title, jsonb_build_object('title', title, 'number', num), '{}',
         case when owner = (select maya from p_cfg) then array[owner] else array[owner, (select maya from p_cfg)] end from p_board
  union all select created_at, 'crm.company.created', 'crm', 'C-' || num, id, owner, name, jsonb_build_object('name', name, 'number', num), '{}', '{}' from p_company
  union all select created_at, 'crm.deal.created', 'crm', 'D-' || num, id, owner, name, jsonb_build_object('name', name, 'number', num, 'stage', stage_key), '{}', '{}' from p_deal
  union all select created_at, 'crm.person.created', 'crm', 'P-' || num, id, owner, full_name, jsonb_build_object('name', full_name, 'number', num), '{}', '{}'
            from p_person where n <= 20000 * (select scale from p_cfg)
  union all select started_at, 'meetings.capture.imported', 'meetings', 'M-' || num, id, owner, title, jsonb_build_object('title', title, 'number', num), '{}', '{}' from p_meeting
  union all select created_at, 'threads.thread.created', 'threads', 'TH-' || num, id, owner, title, jsonb_build_object('title', title, 'number', num), '{}', '{}' from p_thread
) u;
create unique index on p_event (id);
analyze p_event;
insert into events.outbox (id, occurred_at, type, schema_version, module, actor, subject_ref, subject_id, subject_version, payload, acl, facets, correlation_id, feed_seq, published_at)
select id, ts, type, 1, module, jsonb_build_object('type','user','user_id',actor), ref, subject_id, 1, payload,
       jsonb_build_object('data_class', null, 'principals', to_jsonb(principals), 'visibility', case when cardinality(principals) > 0 then 'restricted' else 'org' end),
       facets, pg_temp.uuid7(ts), nextval('events.feed_seq'), ts + interval '1 second'
from (select * from p_event order by ts) o;
-- a small pending batch for the live publisher and consumers (published_at and feed_seq stay NULL).
-- The payloads are valid TaskUpdatedV1 documents: `changes` maps field -> {from, to}, where `to` is the
-- seeded state of the task (status always, priority on every second event) and `from` a plausible earlier
-- value. The task is drawn per event (select-list random() of the generated row), not once per query.
insert into events.outbox (id, occurred_at, type, schema_version, module, actor, subject_ref, subject_id, subject_version, payload, acl, facets, correlation_id)
select pg_temp.uuid7(now()), now() - interval '1 second' * e.i, 'tasks.task.updated', 1, 'tasks', jsonb_build_object('type','user','user_id',t.creator),
       'T-' || t.num, t.id, 1,
       jsonb_build_object('changes',
         jsonb_build_object('status', jsonb_build_object('from',
             case t.status when 'backlog' then 'todo' when 'todo' then 'backlog' when 'in_progress' then 'todo' when 'in_review' then 'in_progress'
                           when 'done' then 'in_review' else 'todo' end, 'to', t.status))
         || case when e.i % 2 = 1 then jsonb_build_object('priority', jsonb_build_object('from', (t.priority + 1) % 5, 'to', t.priority)) else '{}'::jsonb end),
       jsonb_build_object('data_class', null, 'principals', '[]'::jsonb, 'visibility', 'org'), '{}', pg_temp.uuid7(now())
from (select i, 1 + floor(random() * (select tasks from p_cfg))::int as tn from generate_series(1, (select pending from p_cfg)) i) e
join p_task t on t.n = e.tn
where not t.restricted and not t.deleted and t.status <> 'suggested';
insert into events.activity (id, event_id, occurred_at, subject_id, subject_ref, actor, actor_user_id, kind, data, summary, notable, visibility, acl_principals)
select pg_temp.uuid7(e.ts), e.id, e.ts, e.subject_id, e.ref, jsonb_build_object('type','user','user_id',e.actor), e.actor, e.type, e.payload,
       u.display_name || ' ' || (array['created task','created note','created board','added company','added deal','added person','imported meeting','started thread'])
         [array_position(array['tasks.task.created','notes.note.created','boards.board.created','crm.company.created','crm.deal.created','crm.person.created','meetings.capture.imported','threads.thread.created'], e.type)]
         || ' ' || e.ref || ' "' || left(e.title, 80) || '"',
       (e.type in ('tasks.task.created','crm.deal.created') and (hashtext(e.id::text) % 10) = 0),
       case when cardinality(e.principals) > 0 then 'restricted' else 'org' end, e.principals
from p_event e join identity."user" u on u.id = e.actor;
insert into audit.entry (id, occurred_at, category, action, actor, actor_user_id, subject_ref, subject_id, outcome, correlation_id, event_id, details)
select pg_temp.uuid7(e.ts), e.ts, 'domain_write', e.type, jsonb_build_object('type','user','user_id',e.actor), e.actor, e.ref, e.subject_id, 'success', pg_temp.uuid7(e.ts), e.id, '{}'
from p_event e;
-- Consumers must not replay the seeded history: mark the platform consumers as done, and move the cursor of
-- EVERY registered consumer to the head of the seeded feed. The pending batch above has no feed_seq yet, so
-- the publisher gives it numbers above the head and every consumer sees exactly that batch (and nothing
-- older). The consumers that handle tasks.task.updated (activity, audit.domain_writes, search.indexer,
-- inbox.items, shell.notify, crm.tasks, campaigns.tasks) are the intentional ones: their cursor is just
-- before the pending batch, so they process only it. The others have nothing to do with it.
--
-- Source of the list: the consumers the app composes (crates/apps/app/src/modules/mod.rs and builder.rs),
-- each declared with ConsumerSpec::new(NAME, ...) in its module (tasks, ab, shell, web, crm, product,
-- threads, loops, meetings, campaigns, revenue, analytics), plus the platform consumers `activity` and
-- `audit.domain_writes` (crates/platform/events/src/registry.rs) and `search.indexer`
-- (crates/services/search/impl/src/consumer.rs). To refresh when a module adds a consumer:
--   grep -rn "ConsumerSpec::new" -A1 crates --include=*.rs | grep -v tests
-- and add the new name below (names are constants such as `pub const X_CONSUMER: &str = "..."`).
insert into events.processed_event (consumer, event_id) select 'activity', id from p_event
union all select 'audit.domain_writes', id from p_event;
insert into events.consumer (name, last_feed_seq)
select n, (select max(feed_seq) from events.outbox) from unnest(array[
  'activity','audit.domain_writes','search.indexer','inbox.items','shell.notify','shell.email','review.acl','comments.merged',
  'tasks.subscriptions','tasks.crm_merged','tasks.thread_prs','tasks.github',
  'ab.tasks','ab.meetings','ab.metrics',
  'web.goal_metrics','web.crm_intake','web.company_signals','product.company_signals',
  'crm.timeline','crm.tasks','crm.meetings',
  'threads.agents_frozen','threads.user_deactivated','threads.grant_changed','threads.acl_grant_changed',
  'loops.feedback','campaigns.tasks',
  'meetings.granola_import','meetings.task_state','meetings.calendar_ingest','meetings.calendar_connected','meetings.recording_ingest',
  'meetings.crm_merged','meetings.crm_feed','meetings.crm_domain',
  'revenue.signals','revenue.connections','revenue.crm_merged','revenue.inbox','revenue.projections',
  'analytics.annotations_tasks','analytics.crm_sync']) n
on conflict (name) do update set last_feed_seq = greatest(events.consumer.last_feed_seq, excluded.last_feed_seq);

-- ===== search index (what the indexer writes: one main doc per entity + transcript segments) ====
create temp table p_sdoc as
select id as entity_id, ref, module, kind, title, subtitle, body, created_at, updated_at, principals, facets from (
  select t.id, 'T-' || t.num as ref, 'tasks' as module, 'task' as kind, t.title, t.status as subtitle, t.descr as body, t.created_at,
         greatest(t.created_at, coalesce(t.completed_at, t.canceled_at, t.started_at, t.created_at)) as updated_at,
         case when t.restricted then (case when t.creator = (select maya from p_cfg) then array[(select maya from p_cfg)] else array[(select maya from p_cfg), t.creator] end) else '{}'::uuid[] end as principals,
         jsonb_build_object('status', t.status, 'type', t.type_key, 'priority', t.priority, 'assignee_id', t.assignee) as facets
  from p_task t where not t.deleted
  union all select id, 'N-' || num, 'notes', 'note', title, null, body, created_at, created_at, '{}', '{}' from p_note
  union all select id, 'B-' || num, 'boards', 'board', title, null, '', created_at, created_at,
         case when owner = (select maya from p_cfg) then array[owner] else array[owner, (select maya from p_cfg)] end, '{}' from p_board
  union all select id, 'C-' || num, 'crm', 'company', name, relationship, '', created_at, created_at, '{}', jsonb_build_object('relationship', relationship) from p_company
  union all select id, 'D-' || num, 'crm', 'deal', name, stage_key, '', created_at, created_at, '{}', jsonb_build_object('stage', stage_key) from p_deal
  union all select id, 'P-' || num, 'crm', 'person', full_name, title, '', created_at, created_at, '{}', '{}' from p_person
  union all select id, 'M-' || num, 'meetings', 'meeting', title, category, '', started_at, started_at, '{}', jsonb_build_object('kind', kind) from p_meeting
  union all select id, 'TH-' || num, 'threads', 'thread', title, status, '', created_at, created_at,
         case when restricted then (case when owner = (select maya from p_cfg) then array[(select maya from p_cfg)] else array[owner, (select maya from p_cfg)] end) else '{}'::uuid[] end, '{}' from p_thread
) u;
insert into search.document (doc_id, entity_id, ref, module, kind, part, title, subtitle, body, keywords, keyword_text, facets, lang, visibility, acl_principals,
                             occurred_at, updated_at, source_version, doc_sha256)
select pg_temp.uuid7(created_at), entity_id, ref, module, kind, 'main', title, subtitle, body, array[upper(ref)], upper(ref), facets, 'search.english'::regconfig,
       case when cardinality(principals) > 0 then 'restricted' else 'org' end, principals, created_at, updated_at, 1,
       sha256(convert_to(ref || title || body, 'utf8'))
from p_sdoc;
insert into search.entity_state (entity_id, ref, kind, source_version, indexed_at, checked_at)
select entity_id, ref, kind, 1, updated_at, now() from p_sdoc;
-- transcript segment docs: about 12 segments per document
insert into search.document (doc_id, entity_id, ref, module, kind, part, anchor, title, body, keywords, keyword_text, lang, visibility, occurred_at, updated_at, source_version, doc_sha256)
select pg_temp.uuid7(m.started_at), m.id, 'M-' || m.num, 'meetings', 'meeting', 'segment', jsonb_build_object('type', 'segment', 't_ms', g.start_ms, 'end_ms', g.end_ms), m.title, g.body,
       array['M-' || m.num], 'M-' || m.num, 'search.english'::regconfig, 'org', m.started_at, m.started_at, 1, sha256(convert_to(g.body, 'utf8'))
from p_meeting m
join (select transcript_id, min(start_ms) as start_ms, max(end_ms) as end_ms, string_agg(text, ' ' order by seq) as body
      from meetings.transcript_segment group by transcript_id, (seq - 1) / 12) g on g.transcript_id = m.transcript_id;

-- ===== inbox for Maya Lind ======================================================================
create temp table p_inbox as
select pg_temp.uuid7(ca) as id, ca, t.id as task_id, t.num as task_num, t.title, k.type_id, k.class, k.action, k.severity, k.prefix,
       case when r_st < 0.30 then 'open' when r_st < 0.35 then 'snoozed' when r_st < 0.80 then 'done' else 'resolved' end as state,
       r_seen, pg_temp.pick_user(random()) as actor
from (select now() - interval '180 days' * power(random(), 1.2) as ca, 1 + floor(random() * (select tasks from p_cfg))::int as tn,
             1 + floor(random() * 5)::int as ki, random() as r_st, random() as r_seen
      from generate_series(1, (select inbox from p_cfg))) r
join p_task t on t.n = r.tn and not t.restricted
cross join lateral (select (array['tasks.assigned','shell.mentioned','tasks.due_soon','meetings.action_item_suggested','shell.review_requested'])[r.ki] as type_id,
                           (array['assignment','mention','alert','action_item','review_request'])[r.ki] as class,
                           (array['open','open','open','create_task','review'])[r.ki] as action,
                           (array['info','info','warn','info','info'])[r.ki] as severity,
                           (array['Assigned to you: ','You were mentioned in ','Due soon: ','Suggested task: ','Review requested: '])[r.ki] as prefix) k;
insert into shell.inbox_item (id, recipient_id, type_id, class, severity, subject_ref, subject_id, actor, title, primary_action, lifecycle, state, snoozed_until, seen_at,
                              resolved_reason, created_at, updated_at)
select id, (select maya from p_cfg), type_id, class, severity, 'T-' || task_num, task_id, jsonb_build_object('type','user','user_id',actor),
       left(prefix || title, 300), action, 'event', state,
       case when state = 'snoozed' then now() + interval '3 days' end,
       case when state <> 'open' or r_seen < 0.5 then ca + interval '1 hour' end,
       case when state = 'resolved' then 'condition_cleared' end, ca, ca
from p_inbox;
insert into shell.inbox_occurrence (event_id, recipient_id, type_id, subject_id, item_id, folded, at)
select pg_temp.uuid7(ca), (select maya from p_cfg), type_id, task_id, id, false, ca from p_inbox;

-- ===== key sequences: the next created entity continues after the seeded ones ===================
select setval('graph.key_seq_t',  b_t  + tasks)     from p_cfg;
select setval('graph.key_seq_n',  b_n  + notes)     from p_cfg;
select setval('graph.key_seq_b',  b_b  + boards)    from p_cfg;
select setval('graph.key_seq_c',  b_c  + companies) from p_cfg;
select setval('graph.key_seq_d',  b_d  + deals)     from p_cfg;
select setval('graph.key_seq_p',  b_p  + people)    from p_cfg;
select setval('graph.key_seq_m',  b_m  + meetings)  from p_cfg;
select setval('graph.key_seq_th', b_th + threads)   from p_cfg;
select setval('graph.key_seq_l',  b_l  + 20)        from p_cfg;

\if :dry
  rollback;
  \echo 'seed-volume: dry run, rolled back'
\else
  commit;
  analyze;
  \echo 'seed-volume: done'
\endif
