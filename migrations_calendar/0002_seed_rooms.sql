-- Rooms used to be created by the PostgreSQL migrations 0010 and 0018, then copied here with
-- their ids. Now that those tables are gone, a new database gets them from here. On an
-- existing database the rooms are already there, under the same ids, and are left as they are.
INSERT OR IGNORE INTO room (id, name, color) VALUES
    (1, 'Titanic', '#3b82f6'),
    (2, 'Cloclostro', '#626d01');
