CREATE TYPE shade AS ENUM ('light', 'dark');
CREATE DOMAIN intensity AS int CHECK (VALUE > 0);
CREATE TABLE palette(id int, color shade);
CREATE STATISTICS palette_stats ON id, color FROM palette;
CREATE SEQUENCE palette_ids;
CREATE COLLATION palette_sort FROM "C";
CREATE TEXT SEARCH CONFIGURATION palette_search (COPY = pg_catalog.simple);
CREATE VIEW palette_view AS SELECT id FROM palette;
INSERT INTO palette VALUES (17,'dark');
