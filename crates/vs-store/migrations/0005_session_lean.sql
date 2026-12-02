-- Lean sessions: pages load no images, fonts or media.
ALTER TABLE sessions ADD COLUMN lean INTEGER NOT NULL DEFAULT 0;
