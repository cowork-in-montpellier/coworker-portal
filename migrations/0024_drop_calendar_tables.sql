-- The calendar moved to its own SQLite database (see migrations_calendar/), where its data was
-- copied at startup. The old tables are no longer read or written.
DROP TABLE portal_room_booking;
DROP TABLE portal_room;
