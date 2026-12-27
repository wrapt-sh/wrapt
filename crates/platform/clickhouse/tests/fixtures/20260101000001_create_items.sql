-- Fixture schema (fictional): the database comes from the ${fx} placeholder.
CREATE DATABASE IF NOT EXISTS ${fx};

CREATE TABLE IF NOT EXISTS ${fx}.items (id UInt64, name String)
ENGINE = MergeTree ORDER BY id;
