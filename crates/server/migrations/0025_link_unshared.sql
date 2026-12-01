-- What of a person's records and files this place leaves out of what it
-- shares with the places they link (files, profile, templates, images,
-- keys, settings); none is everything.
ALTER TABLE link_settings ADD COLUMN unshared text[] NOT NULL DEFAULT '{}';
