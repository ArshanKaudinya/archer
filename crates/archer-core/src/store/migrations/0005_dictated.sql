-- 1 while the finding's title and body came from a dictated claim; older rows read 0.
ALTER TABLE findings ADD COLUMN dictated INTEGER NOT NULL DEFAULT 0 CHECK (dictated IN (0, 1));
