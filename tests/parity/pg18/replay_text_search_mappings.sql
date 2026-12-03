--
-- Unified Query Algebra
--
-- Copyright (c) 2023-2026 Cognica, Inc.
--

-- Run psql -X -f replay_text_search_mappings.sql < mappings.tsv on PostgreSQL 18.4.
-- Supply the six-column COPY output of text_search_configured_mappings.json.
\set ON_ERROR_STOP on
BEGIN;
CREATE TEMP TABLE mapping_input (
    config_name name, parser_name name, token_id integer, token_alias text,
    sequence_number integer, dictionary_name name
);
\copy mapping_input FROM pstdin

CREATE SCHEMA ts_replay;
SELECT format('CREATE TEXT SEARCH CONFIGURATION ts_replay.%I (PARSER=pg_catalog.%I)', config_name, parser_name)
FROM mapping_input GROUP BY config_name, parser_name ORDER BY config_name
\gexec
SELECT format('ALTER TEXT SEARCH CONFIGURATION ts_replay.%I ADD MAPPING FOR %I WITH %s',
              config_name, token_alias,
              string_agg(format('pg_catalog.%I', dictionary_name), ', ' ORDER BY sequence_number))
FROM mapping_input WHERE dictionary_name IS NOT NULL
GROUP BY config_name, token_alias ORDER BY config_name, token_alias
\gexec

CREATE SCHEMA ts_behavior;
CREATE TEXT SEARCH CONFIGURATION ts_behavior.simple_first (COPY = pg_catalog.english);
ALTER TEXT SEARCH CONFIGURATION ts_behavior.simple_first ALTER MAPPING FOR asciiword WITH pg_catalog.simple, pg_catalog.english_stem;
CREATE TEXT SEARCH CONFIGURATION ts_behavior.stem_first (COPY = pg_catalog.simple);
ALTER TEXT SEARCH CONFIGURATION ts_behavior.stem_first ALTER MAPPING FOR asciiword WITH pg_catalog.english_stem, pg_catalog.simple;
ALTER TEXT SEARCH CONFIGURATION ts_behavior.stem_first DROP MAPPING FOR email;

CREATE TEMP TABLE configurations AS
SELECT c.config, f.replayed, f.id
FROM (VALUES ('pg_catalog', 'simple'), ('pg_catalog', 'english'),
             ('ts_behavior', 'simple_first'), ('ts_behavior', 'stem_first')) AS c(original_schema, config)
CROSS JOIN LATERAL (VALUES (false, format('%I.%I', c.original_schema, c.config)::regconfig),
                           (true, format('ts_replay.%I', c.config)::regconfig)) AS f(replayed, id);

DO $$
BEGIN
    IF EXISTS (
        SELECT c.config, m.maptokentype, m.mapseqno, m.mapdict
        FROM configurations c JOIN pg_catalog.pg_ts_config_map m ON m.mapcfg = c.id
        GROUP BY c.config, m.maptokentype, m.mapseqno, m.mapdict
        HAVING count(*) <> 2
    ) THEN
        RAISE EXCEPTION 'Replayed dictionary mappings differ from the reference';
    END IF;
END
$$;

CREATE TEMP TABLE normalization AS
SELECT c.config, d.doc, c.replayed, to_tsvector(c.id, d.doc) AS vector,
       (SELECT jsonb_agg(jsonb_build_array(t.alias, t.token, t.dictionaries::oid[], t.dictionary::oid, t.lexemes) ORDER BY t.ordinality)
        FROM ts_debug(c.id, d.doc) WITH ORDINALITY AS t) AS tokens
FROM configurations c
CROSS JOIN (VALUES ('The rats were running and co-operating.'),
                   ('Plans@example.org links to https://example.org/a-b.'),
                   ('café Über Москва Ελληνικά naïve beta7.'),
                   ('<b>Faster</b> 7.1.2 -0.25e4 &amp;')) AS d(doc);

DO $$
DECLARE
    mismatch record;
BEGIN
    SELECT src.config, src.doc INTO mismatch FROM normalization src
    JOIN normalization copy USING (config, doc)
    WHERE NOT src.replayed AND copy.replayed
      AND (src.tokens, src.vector) IS DISTINCT FROM (copy.tokens, copy.vector)
    LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'Dictionary replay differs for configuration % and document %', mismatch.config, mismatch.doc;
    END IF;
    IF (SELECT count(*) FROM normalization WHERE replayed) <> 16 OR
       (SELECT sum(jsonb_array_length(tokens)) FROM normalization WHERE replayed) <> 184 THEN
        RAISE EXCEPTION 'Expected 16 configuration/document pairs and 184 tokens';
    END IF;
END
$$;
ROLLBACK;
