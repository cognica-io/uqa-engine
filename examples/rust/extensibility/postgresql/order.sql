--
-- Unified Query Algebra
--
-- Copyright (c) 2023-2026 Cognica, Inc.
--

CREATE FUNCTION rational_cmp(a rational, b rational) RETURNS int LANGUAGE SQL STRICT IMMUTABLE AS $$
    SELECT sign(split_part(a::text, '/', 1)::numeric * split_part(b::text, '/', 2)::numeric
              - split_part(b::text, '/', 1)::numeric * split_part(a::text, '/', 2)::numeric)::int
$$;
CREATE FUNCTION rational_lt(a rational, b rational) RETURNS boolean LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT rational_cmp(a, b) < 0 $$;
CREATE OPERATOR < (LEFTARG = rational, RIGHTARG = rational, FUNCTION = rational_lt);
CREATE FUNCTION rational_le(a rational, b rational) RETURNS boolean LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT rational_cmp(a, b) <= 0 $$;
CREATE OPERATOR <= (LEFTARG = rational, RIGHTARG = rational, FUNCTION = rational_le);
CREATE FUNCTION rational_eq(a rational, b rational) RETURNS boolean LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT rational_cmp(a, b) = 0 $$;
CREATE OPERATOR = (LEFTARG = rational, RIGHTARG = rational, FUNCTION = rational_eq);
CREATE FUNCTION rational_ge(a rational, b rational) RETURNS boolean LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT rational_cmp(a, b) >= 0 $$;
CREATE OPERATOR >= (LEFTARG = rational, RIGHTARG = rational, FUNCTION = rational_ge);
CREATE FUNCTION rational_gt(a rational, b rational) RETURNS boolean LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT rational_cmp(a, b) > 0 $$;
CREATE OPERATOR > (LEFTARG = rational, RIGHTARG = rational, FUNCTION = rational_gt);
CREATE OPERATOR CLASS rational_ops DEFAULT FOR TYPE rational USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 rational_cmp(rational,rational);
