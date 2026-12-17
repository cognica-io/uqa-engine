/*
 * Unified Query Algebra
 *
 * Copyright (c) 2023-2026 Cognica, Inc.
 */

#ifndef UQA_TEST_MODEL_VALUES_H
#define UQA_TEST_MODEL_VALUES_H

#include "test_backup.h"
#include "../../../../examples/extensions/ticks/ticks.h"

typedef struct model_samples {
    uqa_value vector;
    uqa_value tensor;
    uqa_value empty;
    unsigned planned, observed;
} model_samples;

static uint32_t sample_oid(uqa_value_view value) {
    uqa_type type = NULL;
    uint32_t oid;
    CHECK(uqa_value_get_type(value, &type));
    CHECK(uqa_type_get_oid(type, &oid));
    return oid;
}

static void sample_argument(const uqa_model_argument *argument) {
    uqa_type type = NULL;
    uqa_type_kind kind;
    assert(argument->builtin_oid == sample_oid(argument->value) && !argument->export_id);
    CHECK(uqa_value_get_type(argument->value, &type));
    CHECK(uqa_type_get_kind(type, &kind));
    uqa_value copy = NULL;
    CHECK(uqa_value_create_copy(argument->value, &copy));
    assert(sample_oid(copy) == argument->builtin_oid);
    CHECK(uqa_value_destroy(&copy));
    assert(kind == UQA_TYPE_INT16);
    uint8_t is_null;
    CHECK(uqa_value_get_is_null(argument->value, &is_null));
    if (!is_null) {
        int16_t number;
        CHECK(uqa_value_get_int16(argument->value, &number));
        assert(number == 42);
    }
}

static uqa_status UQA_CALL sample_plan(const uqa_model_plan *plan, uqa_model_proposals proposals,
                                       void *data) {
    (void)proposals;
    assert(plan->argument_count == 1);
    if (plan->arguments[0].kind == UQA_MODEL_ARGUMENT_KNOWN) {
        sample_argument(plan->arguments);
        ++((model_samples *)data)->planned;
    }
    return UQA_OK;
}

static uqa_status UQA_CALL sample_begin(const uqa_model_call *call, void *data, void **state) {
    if (call->kind == UQA_MODEL_SCAN) {
        assert(call->argument_count == 1 && call->arguments[0].kind == UQA_MODEL_ARGUMENT_KNOWN);
        sample_argument(call->arguments);
        ++((model_samples *)data)->observed;
        *state = data;
    } else {
        assert(call->kind == UQA_MODEL_CREATE);
        *state = NULL;
    }
    return UQA_OK;
}

static uqa_status UQA_CALL sample_resume(uqa_model_step step, const uqa_model_response *response,
                                         void *state, void *data) {
    if (!state || response->kind == UQA_MODEL_CONSUMED) return uqa_model_step_complete(step, NULL);
    const model_samples *samples = (const model_samples *)data;
    uqa_model_cell cells[] = {
        {samples->vector, 0, 0, {NULL, 0}},
        {samples->tensor, 0, 0, {NULL, 0}},
        {samples->empty, 0, 0, {NULL, 0}}
    };
    return uqa_model_step_emit_rows(step, cells, sizeof(cells) / sizeof(cells[0]));
}

static uqa_status UQA_CALL sample_destroy(void *state, void *data) {
    assert(!state || state == data);
    return UQA_OK;
}

static const float sample_values[] = {1.5f, -2.0f, 0.0f, 4.25f};

static uqa_extension_package sample_package(model_samples *samples, char *manifest, size_t capacity,
                                            const char *source, size_t size) {
    static const uqa_model_optimizer optimizer = {sample_plan, ticks_estimate, NULL, NULL, 0};
    static const uqa_extension_model model = {
        1, ticks_configuration, ticks_record, sample_begin, sample_resume, sample_destroy, &optimizer
    };
    uqa_value number = NULL;
    CHECK(uqa_value_create_int16(42, &number));
    CHECK(uqa_value_create_vector_f32(sample_values, 2, &samples->vector));
    CHECK(uqa_value_create_tensor_f32(sample_values, 2, 2, &samples->tensor));
    CHECK(uqa_value_create_tensor_f32(NULL, 0, 3, &samples->empty));
    int length = snprintf(manifest, capacity,
        "{\"protocol\":1,\"key\":\"org.example.samples\",\"revision\":\"1\",\"extensions\":[{"
        "\"name\":\"samples\",\"default_version\":\"1\",\"control\":{\"relocatable\":true},"
        "\"versions\":[{\"version\":\"1\",\"install\":\"CREATE TYPE unit AS ENUM ('m');\"}],"
        "\"models\":[{\"id\":1,\"name\":\"grid\",\"semantic_revision\":\"1\","
        "\"limits\":{\"configuration_bytes\":256,\"invocation_bytes\":1048576,\"batch_rows\":4,"
        "\"batch_bytes\":4096,\"steps\":16},\"default_format\":1,\"formats\":[{\"id\":1,"
        "\"sections\":[{\"id\":1,\"kind\":\"entities\",\"key_bytes\":8,\"value_bytes\":8}],"
        "\"operations\":[{\"id\":1,\"name\":\"read\",\"arguments\":[{\"name\":\"key\","
        "\"domain\":{\"builtin\":%" PRIu32 "},\"nullable\":true}],\"effect\":{\"scan\":{"
        "\"columns\":[{\"name\":\"v\",\"domain\":{\"builtin\":%" PRIu32 "},\"nullable\":false},"
        "{\"name\":\"t\",\"domain\":{\"builtin\":%" PRIu32 "},\"nullable\":false},"
        "{\"name\":\"e\",\"domain\":{\"tensor\":3},\"nullable\":false}],"
        "\"default_path\":1,\"paths\":[{\"id\":1,\"section\":1}]}}}]}]}]}]}",
        sample_oid(number), sample_oid(samples->vector), sample_oid(samples->tensor));
    assert(length > 0 && (size_t)length < capacity);
    CHECK(uqa_value_destroy(&number));
    uqa_extension_package package = {
        manifest, (size_t)length, NULL, (const uint8_t *)source, size, NULL, 0, &model, 1, samples, NULL
    };
    return package;
}

static void sample_read(uqa_engine engine, uqa_result result) {
    const char *queries[] = {
        "SELECT * FROM uqa_data_model.scan('points','read',42::smallint)",
        "SELECT * FROM uqa_data_model.scan('points','read',NULL::smallint)"
    };
    for (size_t i = 0; i < sizeof(queries) / sizeof(queries[0]); ++i) {
        CHECK(uqa_engine_execute(engine, queries[i], result));
        uqa_value_view field = NULL;
        uqa_vector_view vector;
        uqa_tensor_view tensor;
        CHECK(uqa_result_get_value(result, 0, 0, &field));
        CHECK(uqa_value_get_vector_f32(field, &vector));
        assert(vector.dimensions == 2 && !memcmp(vector.data, sample_values, 2 * sizeof(float)));
        CHECK(uqa_result_get_value(result, 0, 1, &field));
        CHECK(uqa_value_get_tensor_f32(field, &tensor));
        assert(tensor.row_count == 2 && tensor.dimensions == 2 && !memcmp(tensor.data, sample_values, sizeof(sample_values)));
        CHECK(uqa_result_get_value(result, 0, 2, &field));
        CHECK(uqa_value_get_tensor_f32(field, &tensor));
        assert(!tensor.row_count && tensor.dimensions == 3 && !tensor.data);
    }
}

static void sample_install(uqa_engine engine, uqa_result result, model_samples *samples) {
    CHECK(uqa_engine_execute(engine, "CREATE EXTENSION samples; "
        "CALL uqa_data_model.create_instance('points','samples.grid','{}')", result));
    sample_read(engine, result);
    assert(samples->planned && samples->observed == 2);
    uqa_value empty = samples->empty;
    samples->empty = samples->tensor;
    assert(uqa_engine_execute(engine,
        "SELECT * FROM uqa_data_model.scan('points','read',42::smallint)", result) == UQA_ERROR_SQL);
    diagnostic("22023", "dimension mismatch");
    samples->empty = empty;
}

#endif
