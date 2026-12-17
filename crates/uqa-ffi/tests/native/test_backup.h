/*
 * Unified Query Algebra
 *
 * Copyright (c) 2023-2026 Cognica, Inc.
 */

#ifndef UQA_TEST_BACKUP_H
#define UQA_TEST_BACKUP_H

#include <uqa/uqa_backup.h>
#include "test_database.h"

static void check(uqa_status status, const char *file, int line) {
    if (status != UQA_OK) {
        uqa_error error = NULL;
        uqa_string_view message = {NULL, 0};
        if (uqa_error_get_last(&error) == UQA_OK)
            (void)uqa_error_get_message(error, &message);
        fprintf(stderr, "%s:%d: status %d: %.*s\n", file, line, (int)status,
                (int)message.size, message.data == NULL ? "" : message.data);
        abort();
    }
}
#define CHECK(call) check((call), __FILE__, __LINE__)

static void path_for(char *out, size_t size, const char *name) {
    int length = snprintf(out, size, "%s/%s", getenv("UQA_TEST_DATABASE_DIR"), name);
    assert(length > 0 && (size_t)length < size);
}

#endif
