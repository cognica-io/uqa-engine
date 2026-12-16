CREATE TABLE @extschema@.log(id int);
INSERT INTO log SELECT id FROM @extschema:sample_dep@.dep_value;
SELECT pg_extension_config_dump('log','WHERE id > 0');
SELECT pg_extension_config_dump('log','WHERE id > 1');
