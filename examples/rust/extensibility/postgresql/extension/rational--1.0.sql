CREATE TYPE rational;
CREATE FUNCTION rational_in(cstring) RETURNS rational AS 'MODULE_PATHNAME', 'rational_in' LANGUAGE C IMMUTABLE STRICT;
CREATE FUNCTION rational_out(rational) RETURNS cstring AS 'MODULE_PATHNAME', 'rational_out' LANGUAGE C IMMUTABLE STRICT;
CREATE TYPE rational (
    INPUT = rational_in,
    OUTPUT = rational_out,
    INTERNALLENGTH = VARIABLE,
    STORAGE = extended
);
