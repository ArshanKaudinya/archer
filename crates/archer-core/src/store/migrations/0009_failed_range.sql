-- The range job that joined this commit and failed for good, so that the commit is reviewed on
-- its own and the range's failure is known to be made up for once all its commits are reviewed.
ALTER TABLE jobs ADD COLUMN failed_range INTEGER REFERENCES jobs (id);
CREATE INDEX jobs_by_failed_range ON jobs (failed_range) WHERE failed_range IS NOT NULL;
