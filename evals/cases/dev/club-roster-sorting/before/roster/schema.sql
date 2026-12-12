CREATE TABLE members (
    id INTEGER PRIMARY KEY,
    club_id INTEGER NOT NULL,
    first_name TEXT NOT NULL,
    last_name TEXT NOT NULL,
    team TEXT NOT NULL,
    joined_on TEXT NOT NULL -- ISO 8601 date
);
