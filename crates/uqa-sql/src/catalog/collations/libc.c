/*
 * Unified Query Algebra
 *
 * Copyright (c) 2023-2026 Cognica, Inc.
 */

#ifndef _WIN32
#define _GNU_SOURCE 1
#endif
#include <errno.h>
#include <locale.h>
#include <stdio.h>
#include <string.h>
#include <stdint.h>
#include <wctype.h>
#ifdef _WIN32
#include <windows.h>
#else
#include <langinfo.h>
#if defined(__APPLE__) || defined(__FreeBSD__)
#include <xlocale.h>
#endif
#ifdef __GLIBC__
#include <gnu/libc-version.h>
#endif
#endif

#ifndef _WIN32
static int ascii_locale(const char *name)
{
    return strcmp(name, "C") == 0 || strcmp(name, "POSIX") == 0;
}
#endif

/* The codeset is independent of the process's current locale. Some operating
 * systems cannot identify a codeset for an uninstalled name. The caller then
 * lets the actual locale open report the error, as PostgreSQL does. */
void uqa_sql_libc_codeset(const char *name, char *buffer, size_t capacity)
{
    buffer[0] = '\0';
#ifndef _WIN32
    if (!ascii_locale(name)) {
        locale_t loc = newlocale(LC_CTYPE_MASK, name, (locale_t) 0);
        if (loc) {
            const char *encoding = nl_langinfo_l(CODESET, loc);
            if (encoding) {
                snprintf(buffer, capacity, "%s", encoding);
            }
            freelocale(loc);
        }
    }
#else
    (void) name;
    (void) capacity;
#endif
}

/* The caller owns the returned locale. The category identifies which setting
 * failed. Windows requires the two category names to agree. */
void *uqa_sql_libc_open(const char *collate, const char *ctype, int *category,
                        int *error_number, char *message, size_t capacity)
{
    *category = 1;
    errno = 0;
#ifdef _WIN32
    if (strcmp(collate, ctype) != 0) {
        *category = -1;
        return NULL;
    }
    _locale_t loc = _create_locale(LC_ALL, ctype);
#else
    locale_t loc = (locale_t) 0;
    if (strcmp(collate, ctype) == 0) {
        loc = newlocale(LC_COLLATE_MASK | LC_CTYPE_MASK, collate, (locale_t) 0);
    } else {
        loc = newlocale(LC_COLLATE_MASK, collate, (locale_t) 0);
        if (loc) {
            *category = 2;
            locale_t combined = newlocale(LC_CTYPE_MASK, ctype, loc);
            if (!combined) {
                int saved = errno;
                freelocale(loc);
                errno = saved;
            }
            loc = combined;
        }
    }
#endif
    if (loc) {
        return loc;
    }
    *error_number = errno ? errno : ENOENT;
    snprintf(message, capacity, "%s", strerror(*error_number));
    return NULL;
}

void uqa_sql_libc_close(void *locale)
{
#ifdef _WIN32
    _free_locale((_locale_t) locale);
#else
    freelocale((locale_t) locale);
#endif
}

uint32_t uqa_sql_libc_case(void *locale, uint32_t character, int upper)
{
#ifdef _WIN32
    if (character > UINT16_MAX)
        return character;
    return upper ? _towupper_l((wint_t) character, (_locale_t) locale)
                 : _towlower_l((wint_t) character, (_locale_t) locale);
#else
    return upper ? towupper_l((wint_t) character, (locale_t) locale)
                 : towlower_l((wint_t) character, (locale_t) locale);
#endif
}

/* Predicate values follow uqa_pg_regex::CtypeOperation. */
int uqa_sql_libc_classify(void *locale, uint32_t character, uint32_t operation)
{
#ifdef _WIN32
    if (character > UINT16_MAX)
        return 0;
#define UQA_ISW(name) _isw##name##_l((wint_t) character, (_locale_t) locale)
#else
#define UQA_ISW(name) isw##name##_l((wint_t) character, (locale_t) locale)
#endif
    switch (operation) {
        case 0: return UQA_ISW(digit);
        case 1: return UQA_ISW(alpha);
        case 2: return UQA_ISW(alnum);
        case 3: return UQA_ISW(upper);
        case 4: return UQA_ISW(lower);
        case 5: return UQA_ISW(graph);
        case 6: return UQA_ISW(print);
        case 7: return UQA_ISW(punct);
        case 8: return UQA_ISW(space);
        default: return 0;
    }
#undef UQA_ISW
}

#ifdef _WIN32
int uqa_sql_libc_compare(void *locale, const wchar_t *left, const wchar_t *right)
{
    return _wcscoll_l(left, right, (_locale_t) locale);
}
#else
int uqa_sql_libc_compare(void *locale, const char *left, const char *right)
{
    return strcoll_l(left, right, (locale_t) locale);
}
#endif

/* Returns zero if this platform does not expose a version, or an OS error
 * for a failed lookup. POSIX and C locale variants are filtered by the caller. */
unsigned long uqa_sql_libc_version(const char *name, char *buffer, size_t capacity)
{
    buffer[0] = '\0';
#if defined(__GLIBC__)
    (void) name;
    snprintf(buffer, capacity, "%s", gnu_get_libc_version());
#elif defined(LC_VERSION_MASK)
    locale_t loc = newlocale(LC_COLLATE_MASK, name, (locale_t) 0);
    if (!loc) {
        return errno ? (unsigned long) errno : (unsigned long) ENOENT;
    }
    const char *version = querylocale(LC_COLLATE_MASK | LC_VERSION_MASK, loc);
    if (version) {
        snprintf(buffer, capacity, "%s", version);
    }
    freelocale(loc);
#elif defined(_WIN32)
    NLSVERSIONINFOEX version = {0};
    WCHAR wide_name[LOCALE_NAME_MAX_LENGTH];
    version.dwNLSVersionInfoSize = sizeof(version);
    if (!MultiByteToWideChar(CP_ACP, 0, name, -1, wide_name, LOCALE_NAME_MAX_LENGTH)) {
        return 0;
    }
    if (!GetNLSVersionEx(COMPARE_STRING, wide_name, &version)) {
        DWORD error = GetLastError();
        return error == ERROR_INVALID_PARAMETER ? 0 : error;
    }
    snprintf(buffer, capacity, "%lu.%lu,%lu.%lu",
             (version.dwNLSVersion >> 8) & 0xFFFF, version.dwNLSVersion & 0xFF,
             (version.dwDefinedVersion >> 8) & 0xFFFF, version.dwDefinedVersion & 0xFF);
#else
    (void) name;
    (void) capacity;
#endif
    return 0;
}
