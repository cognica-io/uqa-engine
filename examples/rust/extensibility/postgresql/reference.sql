\set ON_ERROR_STOP on
CREATE EXTENSION rational;
CREATE FUNCTION pg_temp.probe(literal text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
    RETURN literal::rational::text;
EXCEPTION WHEN OTHERS THEN
    RETURN SQLSTATE;
END;
$$;

SELECT encode(convert_to(literal, 'UTF8'), 'hex'), pg_temp.probe(literal)
FROM unnest(ARRAY[
    '2/6', E' -010/-0002 \n', '+0/-3', '10/-15', '-11', '1/+25',
    '340282366920938463463374607431768211456/4',
    '-12345678901234567890123456789012345678901234567890/30',
    '', ' ', '+', '2/3/4', '3 /2', '1/ 2', '2.0', '1e10', 'NaN', '--1', '⅔', U&'\00A01',
    '1/0', '0/-0', '1/+000'
]) AS t(literal);
