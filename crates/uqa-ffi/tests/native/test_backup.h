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

static void prepare_restore(uqa_restore_job job) {
    uqa_restore_phase phase = 0;
    CHECK(uqa_restore_job_get_phase(job, &phase));
    while (phase == UQA_RESTORE_READING || phase == UQA_RESTORE_VALIDATING)
        CHECK(uqa_restore_job_advance(job, 65536, &phase));
    assert(phase == UQA_RESTORE_PREPARED || phase == UQA_RESTORE_PUBLISHING ||
           phase == UQA_RESTORE_COMPLETE);
}

#endif
