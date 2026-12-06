-- Why the validators refused a library file (kls-core library_fs), shown
-- on the Library screen next to the file.
ALTER TABLE library_fs ADD COLUMN refused_reason TEXT NOT NULL DEFAULT '';
