-- A semicolon inside a string; and a comment; with semicolons.
INSERT INTO ${fx}.items (id, name) VALUES (1, 'alpha;one');
/* another; comment */
INSERT INTO ${fx}.items (id, name) VALUES (2, 'it''s ${fx}');
