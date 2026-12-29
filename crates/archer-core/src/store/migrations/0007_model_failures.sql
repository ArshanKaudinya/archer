-- How many runs of the job reached the model server and failed there since it was last queued
-- afresh; older rows read 0.
ALTER TABLE jobs ADD COLUMN model_failures INTEGER NOT NULL DEFAULT 0;
