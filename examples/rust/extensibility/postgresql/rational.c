/*
 * Unified Query Algebra
 *
 * Copyright (c) 2023-2026 Cognica, Inc.
 */

/* Independent PostgreSQL test type using numeric arithmetic. */
#include "postgres.h"
#include "fmgr.h"
#include "utils/builtins.h"
#include "utils/fmgrprotos.h"

PG_MODULE_MAGIC;

PG_FUNCTION_INFO_V1(rational_in);
PG_FUNCTION_INFO_V1(rational_out);

static bool
ascii_space(char ch)
{
    return ch == ' ' || (ch >= '\t' && ch <= '\r');
}

static const char *
scan_integer(const char *start)
{
    const char *digits = start;
    const char *end;

    if (*digits == '+' || *digits == '-')
        ++digits;
    end = digits;
    while (*end >= '0' && *end <= '9')
        ++end;
    if (end == digits)
        ereport(ERROR, (errcode(ERRCODE_INVALID_TEXT_REPRESENTATION),
                        errmsg("expected decimal integer")));
    return end;
}

static Datum
integer(const char *start, const char *end)
{
    char *literal = pnstrdup(start, end - start);

    return DirectFunctionCall3(numeric_in, CStringGetDatum(literal),
                              ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

static const char *
quotient(Datum value, Datum divisor)
{
    Datum result = DirectFunctionCall2(numeric_div_trunc, value, divisor);

    return DatumGetCString(DirectFunctionCall1(numeric_out, result));
}

Datum
rational_in(PG_FUNCTION_ARGS)
{
    const char *start = PG_GETARG_CSTRING(0);
    const char *end;
    const char *divisor_start = NULL;
    const char *divisor_end = NULL;
    const char *tail;
    Datum numerator;
    Datum denominator;
    Datum factor;
    Datum zero = DirectFunctionCall1(int4_numeric, Int32GetDatum(0));

    while (ascii_space(*start))
        ++start;
    end = scan_integer(start);
    if (*end == '/')
    {
        divisor_start = end + 1;
        divisor_end = scan_integer(divisor_start);
    }
    tail = divisor_end ? divisor_end : end;
    while (ascii_space(*tail))
        ++tail;
    if (*tail)
        ereport(ERROR, (errcode(ERRCODE_INVALID_TEXT_REPRESENTATION),
                        errmsg("unexpected rational suffix")));

    numerator = integer(start, end);
    denominator = divisor_start ? integer(divisor_start, divisor_end)
                                : DirectFunctionCall1(int4_numeric, Int32GetDatum(1));
    if (DatumGetBool(DirectFunctionCall2(numeric_eq, denominator, zero)))
        ereport(ERROR, (errcode(ERRCODE_DIVISION_BY_ZERO),
                        errmsg("division by zero")));
    factor = DirectFunctionCall2(numeric_gcd, numerator, denominator);
    if (DatumGetBool(DirectFunctionCall2(numeric_lt, denominator, zero)))
        factor = DirectFunctionCall1(numeric_uminus, factor);

    PG_RETURN_TEXT_P(cstring_to_text(psprintf("%s/%s",
                                             quotient(numerator, factor),
                                             quotient(denominator, factor))));
}

Datum
rational_out(PG_FUNCTION_ARGS)
{
    PG_RETURN_CSTRING(text_to_cstring(PG_GETARG_TEXT_PP(0)));
}
