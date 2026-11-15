ALTER TABLE sessions ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;

-- Existing sessions keep the alphabetical order they were shown in so far.
UPDATE sessions SET sort_order = (
    SELECT COUNT(*) FROM sessions AS earlier
    WHERE earlier.name < sessions.name
       OR (earlier.name = sessions.name AND earlier.id < sessions.id)
);
