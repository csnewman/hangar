-- What of a person's records and files this place leaves out of what it
-- shares with the places they link (files, profile, templates, images,
-- keys, settings), a JSON array; none is everything.
ALTER TABLE link_settings ADD COLUMN unshared TEXT NOT NULL DEFAULT '[]';
