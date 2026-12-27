CREATE TABLE IF NOT EXISTS ${fx}.marker (id UInt8) ENGINE = MergeTree ORDER BY id;
INSERT INTO ${fx}.later SELECT 7;
