-- Empty placeholders satisfy the schema. Authentication is outside the replay.
INSERT INTO users (id, username, password, role) VALUES
    (7, 'fixture-7', '', 'owner'),
    (8, 'fixture-8', '', 'viewer'),
    (9, 'fixture-9', '', 'writer');
