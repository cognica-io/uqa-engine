/*
 * Unified Query Algebra
 *
 * Copyright (c) 2023-2026 Cognica, Inc.
 */

#ifndef UQA_EXAMPLE_TICKS_H
#define UQA_EXAMPLE_TICKS_H

#include <uqa/uqa_extension.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* Exports, formats and operations from package.json. */
enum {
    TICKS_TYPE = 1, TICKS_FORMAT = 1, TICKS_CLOCK = 1, TICKS_ENTRIES = 1,
    TICKS_PLAIN = 1, TICKS_TAGGED = 2, TICKS_LOOKUP = 2,
    TICKS_WORD = sizeof(int64_t)
};

static void ticks_encode(uint8_t *out, uint64_t value) {
    for (size_t i = TICKS_WORD; i > 0; --i) {
        out[i - 1] = (uint8_t)value;
        value >>= 8;
    }
}

static void ticks_key(uint8_t *out, int64_t item) {
    ticks_encode(out, (uint64_t)item ^ ((uint64_t)INT64_MAX + 1));
}

static uqa_status ticks_integer(uqa_string_view text, int64_t *out) {
    if (!text.size) return UQA_ERROR_INVALID_ARGUMENT;
    int negative = text.data[0] == '-';
    size_t start = negative || text.data[0] == '+' ? 1 : 0;
    if (start == text.size) return UQA_ERROR_INVALID_ARGUMENT;
    uint64_t magnitude = 0;
    uint64_t limit = (uint64_t)INT64_MAX + (uint64_t)negative;
    for (size_t i = start; i < text.size; ++i) {
        unsigned digit = (unsigned)(text.data[i] - '0');
        if (digit > 9 || magnitude > (limit - digit) / 10)
            return UQA_ERROR_INVALID_ARGUMENT;
        magnitude = magnitude * 10 + digit;
    }
    *out = magnitude > (uint64_t)INT64_MAX ? INT64_MIN :
           (negative ? -(int64_t)magnitude : (int64_t)magnitude);
    return UQA_OK;
}

static uqa_status UQA_CALL ticks_validate(const uqa_extension_type_context *context,
                                           uqa_bytes_view bytes, void *data) {
    (void)data;
    return context->identity.format == TICKS_FORMAT && bytes.size == TICKS_WORD
        ? UQA_OK : UQA_ERROR_INVALID_ARGUMENT;
}

static uqa_status UQA_CALL ticks_input(const uqa_extension_type_context *context,
                                        uqa_string_view text, uqa_extension_writer writer,
                                        void *data) {
    (void)context;
    (void)data;
    int64_t number;
    uqa_status status = ticks_integer(text, &number);
    if (status != UQA_OK) return status;
    uint8_t bytes[TICKS_WORD];
    ticks_encode(bytes, (uint64_t)number);
    return uqa_extension_writer_write_bytes(writer, bytes, sizeof(bytes));
}

static uqa_status UQA_CALL ticks_output(const uqa_extension_type_context *context,
                                         uqa_bytes_view bytes, uqa_extension_writer writer,
                                         void *data) {
    uqa_status status = ticks_validate(context, bytes, data);
    if (status != UQA_OK) return status;
    uint64_t bits = 0;
    for (size_t i = 0; i < bytes.size; ++i) bits = (bits << 8) | bytes.data[i];
    int64_t value = bits > (uint64_t)INT64_MAX ? -1 - (int64_t)~bits : (int64_t)bits;
    char text[sizeof("-9223372036854775808")];
    int size = snprintf(text, sizeof(text), "%" PRId64, value);
    if (size < 0 || (size_t)size >= sizeof(text)) return UQA_ERROR_RANGE;
    return uqa_extension_writer_write_text_n(writer, text, (size_t)size);
}

static uqa_status UQA_CALL ticks_transfer(const uqa_extension_type_context *context,
                                           uqa_bytes_view bytes, uqa_extension_writer writer,
                                           void *data) {
    uqa_status status = ticks_validate(context, bytes, data);
    if (status != UQA_OK) return status;
    return uqa_extension_writer_write_bytes(writer, bytes.data, bytes.size);
}

static size_t ticks_prefix(uint32_t format) {
    return format == TICKS_PLAIN ? 0 : 1;
}

static uqa_status UQA_CALL ticks_configuration(const uqa_model_definition *definition,
                                                void *data) {
    (void)data;
    uqa_string_view json = definition->configuration;
    const char empty[] = "{}";
    size_t matched = 0;
    for (size_t i = 0; i < json.size; ++i) {
        char c = json.data[i];
        if (c == ' ' || c == '\t' || c == '\r' || c == '\n') continue;
        if (matched == sizeof(empty) - 1 || c != empty[matched++]) return UQA_ERROR_INVALID_ARGUMENT;
    }
    return matched == sizeof(empty) - 1 ? UQA_OK : UQA_ERROR_INVALID_ARGUMENT;
}

static uqa_status UQA_CALL ticks_record(const uqa_model_definition *definition,
                                        uint32_t section, const uqa_model_record *record,
                                        void *data) {
    (void)data;
    size_t prefix = ticks_prefix(definition->format);
    if (section != TICKS_ENTRIES || record->key.size != TICKS_WORD ||
        record->value.size != TICKS_WORD + prefix ||
        (prefix && record->value.data[0] != definition->format))
        return UQA_ERROR_INVALID_ARGUMENT;
    return UQA_OK;
}

typedef struct ticks_operation {
    uint32_t kind;
    uint32_t rows;
    uint32_t format;
    uint32_t source;
    int64_t item;
    uint8_t key[TICKS_WORD];
    uint8_t last[TICKS_WORD];
    uint8_t replacement[1 + TICKS_WORD];
    uint8_t deleting;
    int point;
    int more;
} ticks_operation;

static uqa_status ticks_field(uqa_value_view document, const char *name,
                              int64_t *number, uint8_t *is_null) {
    uqa_value field = NULL;
    uqa_status status = uqa_value_create_json_string_field(document, name, &field);
    if (status == UQA_DONE || status == UQA_ERROR_TYPE) return UQA_ERROR_INVALID_ARGUMENT;
    if (status != UQA_OK) return status;
    status = uqa_value_get_is_null(field, is_null);
    if (status == UQA_OK && !*is_null) {
        uqa_string_view text;
        status = uqa_value_get_text(field, &text);
        if (status == UQA_OK) status = ticks_integer(text, number);
    }
    uqa_status cleanup = uqa_value_destroy(&field);
    return status == UQA_OK ? cleanup : status;
}

static uqa_status ticks_initialize(ticks_operation *op, const uqa_model_call *call) {
    op->kind = call->kind;
    op->rows = call->limits.batch_rows;
    op->format = call->definition.format;
    if (call->kind == UQA_MODEL_CREATE) return UQA_OK;
    if (call->kind == UQA_MODEL_MIGRATE) {
        op->source = call->source.format;
        return UQA_OK;
    }
    if (call->argument_count != 1 || call->arguments[0].kind != UQA_MODEL_ARGUMENT_KNOWN)
        return UQA_ERROR_INVALID_ARGUMENT;
    uqa_value_view argument = call->arguments[0].value;
    if (call->kind == UQA_MODEL_APPLY) {
        uint8_t missing = 0;
        int64_t value = 0;
        uqa_status status = ticks_field(argument, "item", &op->item, &missing);
        if (status != UQA_OK) return status;
        if (missing) return UQA_ERROR_INVALID_ARGUMENT;
        status = ticks_field(argument, "value", &value, &op->deleting);
        if (status != UQA_OK) return status;
        op->replacement[0] = (uint8_t)op->format;
        ticks_encode(op->replacement + ticks_prefix(op->format), (uint64_t)value);
        op->point = 1;
    } else {
        uqa_status status = uqa_value_get_int64(argument, &op->item);
        if (status != UQA_OK) return status;
        op->point = call->access.path == TICKS_LOOKUP;
    }
    ticks_key(op->key, op->item);
    uqa_bytes_view payload = call->access.payload;
    if (payload.size && (payload.size != TICKS_WORD ||
        memcmp(payload.data, op->key, TICKS_WORD) != 0)) return UQA_ERROR_INVALID_ARGUMENT;
    return UQA_OK;
}

static uqa_status UQA_CALL ticks_begin(const uqa_model_call *call, void *data, void **state) {
    (void)data;
    ticks_operation *op = (ticks_operation *)calloc(1, sizeof(*op));
    if (!op) return UQA_ERROR_OUT_OF_MEMORY;
    uqa_status status = ticks_initialize(op, call);
    if (status == UQA_OK) *state = op;
    else free(op);
    return status;
}

static uqa_status UQA_CALL ticks_destroy(void *state, void *data) {
    (void)data;
    free(state);
    return UQA_OK;
}

static uqa_status ticks_result(uqa_model_step step, int64_t number, const uint8_t *reading) {
    uqa_value value = NULL;
    uqa_status status = uqa_value_create_int64(number, &value);
    if (status != UQA_OK) return status;
    uqa_model_cell cells[] = {
        {value, 0, 0, {NULL, 0}},
        {NULL, TICKS_TYPE, TICKS_FORMAT, {reading, TICKS_WORD}}
    };
    status = reading ? uqa_model_step_emit_rows(step, cells, 2)
                     : uqa_model_step_complete(step, cells);
    uqa_status cleanup = uqa_value_destroy(&value);
    return status == UQA_OK ? cleanup : status;
}

static uqa_status ticks_edit(uqa_model_step step, ticks_operation *op,
                             const uqa_model_response *page) {
    const uqa_bytes_view *previous = page->record_count ? &page->records[0].value : NULL;
    uqa_bytes_view bytes = {op->replacement, ticks_prefix(op->format) + TICKS_WORD};
    const uqa_bytes_view *replacement = op->deleting ? NULL : &bytes;
    if ((!previous && !replacement) || (previous && replacement &&
        previous->size == bytes.size && memcmp(previous->data, bytes.data, bytes.size) == 0))
        return ticks_result(step, 0, NULL);
    return uqa_model_step_replace(step, TICKS_ENTRIES, op->key, TICKS_WORD, previous, replacement);
}

static uqa_status ticks_next(uqa_model_step step, ticks_operation *op) {
    if (!op->more) return uqa_model_step_complete(step, NULL);
    uqa_model_bound lower = {{op->last, TICKS_WORD}, 0};
    return uqa_model_step_read_range(step, TICKS_ENTRIES, &lower, NULL, op->rows);
}

static uqa_status UQA_CALL ticks_resume(uqa_model_step step, const uqa_model_response *response,
                                        void *state, void *data) {
    (void)data;
    ticks_operation *op = (ticks_operation *)state;
    if (op->kind == UQA_MODEL_CREATE || response->kind == UQA_MODEL_CONSUMED)
        return uqa_model_step_complete(step, NULL);
    if (response->kind == UQA_MODEL_BEGIN) {
        if (op->point) return uqa_model_step_read_key(step, TICKS_ENTRIES, op->key, TICKS_WORD);
        return uqa_model_step_read_range(step, TICKS_ENTRIES, NULL, NULL, op->rows);
    }
    if (response->kind == UQA_MODEL_STAGED)
        return op->kind == UQA_MODEL_APPLY ? ticks_result(step, 1, NULL) : ticks_next(step, op);
    if (response->kind != UQA_MODEL_PAGE) return UQA_ERROR_STATE;
    if (op->kind == UQA_MODEL_APPLY) return ticks_edit(step, op, response);

    op->more = response->more;
    for (size_t i = 0; i < response->record_count; ++i) {
        const uqa_model_record *record = &response->records[i];
        if (record->key.size != TICKS_WORD) return UQA_ERROR_INVALID_ARGUMENT;
        memcpy(op->last, record->key.data, TICKS_WORD);
        size_t prefix = ticks_prefix(op->kind == UQA_MODEL_MIGRATE ? op->source : op->format);
        if (record->value.size != TICKS_WORD + prefix) return UQA_ERROR_INVALID_ARGUMENT;
        const uint8_t *reading = record->value.data + prefix;
        if (op->kind == UQA_MODEL_MIGRATE) {
            size_t target = ticks_prefix(op->format);
            uint8_t bytes[1 + TICKS_WORD];
            bytes[0] = (uint8_t)op->format;
            memcpy(bytes + target, reading, TICKS_WORD);
            uqa_bytes_view value = {bytes, target + TICKS_WORD};
            uqa_status status = uqa_model_step_replace(step, TICKS_ENTRIES, record->key.data,
                                                       TICKS_WORD, NULL, &value);
            if (status != UQA_OK) return status;
        } else if (memcmp(op->key, op->last, TICKS_WORD) == 0) {
            return ticks_result(step, op->item, reading);
        }
    }
    if (op->kind == UQA_MODEL_MIGRATE && response->record_count) return UQA_OK;
    return ticks_next(step, op);
}

static uqa_status UQA_CALL ticks_properties(const uqa_model_plan *plan, void *data, size_t *index) {
    (void)plan;
    (void)data;
    *index = 0;
    return UQA_OK;
}

static uqa_status UQA_CALL ticks_propose(const uqa_model_plan *plan,
                                         uqa_model_proposals proposals, void *data) {
    (void)data;
    uqa_model_access lookup = {TICKS_LOOKUP, 1, {UQA_MODEL_PREDICATE_EQUAL, 1, 0, 0, 0}, {NULL, 0}};
    uint8_t key[TICKS_WORD];
    if (plan->argument_count != 1) return UQA_ERROR_INVALID_ARGUMENT;
    if (plan->arguments[0].kind == UQA_MODEL_ARGUMENT_KNOWN) {
        int64_t item;
        uqa_status status = uqa_value_get_int64(plan->arguments[0].value, &item);
        if (status != UQA_OK && status != UQA_ERROR_NULL) return status;
        if (status == UQA_OK) {
            ticks_key(key, item);
            lookup.payload.data = key;
            lookup.payload.size = TICKS_WORD;
        }
    }
    return uqa_model_proposals_emit(proposals, &lookup);
}

static uqa_status UQA_CALL ticks_estimate(const uqa_model_plan *plan, const uqa_model_access *access,
                                          void *data, uqa_model_work *work) {
    (void)data;
    /* The ticks examples use the same initial cardinality until ANALYZE. */
    uint64_t count = plan->statistics_count ? (uint64_t)plan->statistics[0].records : 1024;
    uint64_t rows = count ? 1 : 0;
    uint64_t inspected = access->path == TICKS_LOOKUP ? rows : count;
    uint64_t width = 2 * TICKS_WORD + ticks_prefix(plan->definition.format);
    if (inspected > UINT64_MAX / width) return UQA_ERROR_RANGE;
    uqa_model_work estimate = {1, inspected, rows, inspected * width, inspected, width, 0, 1};
    *work = estimate;
    return UQA_OK;
}

static uqa_extension_package ticks_package(const char *manifest, size_t manifest_size,
                                            const uint8_t *artifact, size_t artifact_size) {
    static const uqa_extension_type type = {
        TICKS_TYPE, ticks_validate, ticks_input, ticks_output, ticks_transfer, ticks_transfer
    };
    static const uint32_t position = 0;
    static const uqa_model_key key = {&position, 1};
    static const uqa_model_optimizer optimizer = {
        ticks_propose, ticks_estimate, ticks_properties, &key, 1
    };
    static const uqa_extension_model model = {
        TICKS_CLOCK, ticks_configuration, ticks_record, ticks_begin, ticks_resume, ticks_destroy,
        &optimizer
    };
    uqa_extension_package package = {
        manifest, manifest_size, NULL, artifact, artifact_size, &type, 1, &model, 1, NULL, NULL
    };
    return package;
}

#endif /* UQA_EXAMPLE_TICKS_H */
