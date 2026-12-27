-- Create the gadget table (a fixture proving schema isolation from widgets).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE fx_gadgets.gadget (
    id uuid PRIMARY KEY,
    label text NOT NULL
);
