CREATE TABLE donors (
    id integer PRIMARY KEY,
    name text NOT NULL,
    last_donation date,
    haemoglobin integer NOT NULL -- g/L, from the donor's latest finger-prick test
);

CREATE TABLE sessions (
    id integer PRIMARY KEY,
    venue text NOT NULL,
    held_on date NOT NULL,
    capacity integer NOT NULL
);

-- The donor's next visit. The row is removed once the session is over.
CREATE TABLE bookings (
    donor_id integer PRIMARY KEY REFERENCES donors (id),
    session_id integer NOT NULL REFERENCES sessions (id)
);
