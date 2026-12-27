CREATE TABLE IF NOT EXISTS ${fx}.events (
    uuid UUID,
    name String,
    properties JSON
) ENGINE = MergeTree ORDER BY uuid;
