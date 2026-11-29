\set ON_ERROR_STOP on
\pset tuples_only on
\pset format unaligned

-- PostgreSQL 18.4's textregexeq is the operation AGE 1.8 uses for two agtype strings.
CREATE FUNCTION pg_temp.regex_result(subject text, pattern text) RETURNS text
LANGUAGE plpgsql AS $function$
BEGIN
    RETURN (subject ~ (pattern COLLATE "C"))::text;
EXCEPTION WHEN OTHERS THEN
    RETURN SQLSTATE || ' ' || SQLERRM;
END
$function$;

SELECT json_build_array(subject, pattern, pg_temp.regex_result(subject, pattern))
FROM (VALUES
    ('aa', '(a)\1'),
    ('ab', '(?<=a)b'),
    ('ab', 'a(?=b)'),
    ('a b', '\mb'),
    ('a b', 'a\M'),
    ('a b', '\yb'),
    ('a b', 'a\Y'),
    ('a b', 'b\Z'),
    ('a b', 'a\b'),
    ('a b', 'a\B'),
    ('a b', '[[:<:]]b'),
    ('a b', '[[:>:]]'),
    ('a b', '\<b'),
    ('.', '[[.a.]]'),
    ('a.c', '***=a.c'),
    ('a+', '(?b)a+'),
    ('a', '(?e)a'),
    ('(', '(?q)('),
    (E'a\nb', 'a.b'),
    (E'a\nb', '(?n)a.b'),
    (E'a\nb', '(?p)a.b'),
    (E'a\nb', '(?w)a.b'),
    (E'a\nb', '(?s)a.b'),
    (E'a\nb', '(?m)a.b'),
    ('a', '(?c)A'),
    ('ab', '(?t)ab'),
    ('ab', '(?x)a b'),
    ('aB', 'a(?i)b'),
    ('a', '(?P<n>a)'),
    ('a', '(?U)a+'),
    ('a', '\pL'),
    ('a', '\p{L}'),
    ('a', 'b\z'),
    ('a', 'a{256}'),
    ('a', '('),
    ('a', '['),
    ('é', '(?i)É'),
    ('é', '[[:alpha:]]'),
    ('é', '\w'),
    ('é', '\d'),
    ('٣', '\d'),
    ('中', '[[:alpha:]]'),
    ('A', '\x41'),
    ('A', '\u0041'),
    ('abc', 'b'),
    ('', ''),
    (NULL, '('),
    ('a', NULL)
) AS cases(subject, pattern);
