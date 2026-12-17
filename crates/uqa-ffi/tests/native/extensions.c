/*
 * Unified Query Algebra
 *
 * Copyright (c) 2023-2026 Cognica, Inc.
 */

#include "test_backup.h"
#include "../../../../examples/extensions/ticks/ticks.h"

typedef struct observations {
    int releases, starts, ends, migrations, point_reads, proposals, estimates, properties;
    int bad_step, bad_writer, reject_plan, bad_begin;
    uqa_status reject_begin;
    int reject_input;
} observations;

static uqa_status UQA_CALL release_data(void *data) {
    ++((observations *)data)->releases;
    return UQA_OK;
}

static uqa_status UQA_CALL begin(const uqa_model_call *call, void *data, void **state) {
    observations *seen = (observations *)data;
    if (seen->reject_begin)
        return uqa_callback_fail(seen->reject_begin, "model rejected the command");
    uqa_status status = ticks_begin(call, data, state);
    if (status != UQA_OK) return status;
    ++seen->starts;
    if (seen->bad_begin) (void)uqa_callback_fail(UQA_ERROR_IO, "created with an error");
    if (call->kind == UQA_MODEL_MIGRATE) {
        assert(call->source.format == TICKS_PLAIN && call->definition.format == TICKS_TAGGED);
        ++seen->migrations;
    }
    if (call->kind == UQA_MODEL_SCAN && call->access.path == TICKS_LOOKUP) ++seen->point_reads;
    return status;
}

static uqa_status UQA_CALL destroy(void *state, void *data) {
    ++((observations *)data)->ends;
    return ticks_destroy(state, data);
}

static uqa_status UQA_CALL resume(uqa_model_step step, const uqa_model_response *response,
                                   void *state, void *data) {
    if (((observations *)data)->bad_step && response->kind == UQA_MODEL_STAGED) {
        CHECK(ticks_resume(step, response, state, data));
        assert(uqa_model_step_complete(step, NULL) == UQA_ERROR_STATE);
        return UQA_OK;
    }
    return ticks_resume(step, response, state, data);
}

static uqa_status UQA_CALL input(const uqa_extension_type_context *context, uqa_string_view text,
                                 uqa_extension_writer writer, void *data) {
    if (((observations *)data)->reject_input)
        return uqa_callback_fail(UQA_ERROR_INVALID_ARGUMENT, "codec rejected the literal");
    if (((observations *)data)->bad_writer) {
        uqa_engine other = NULL;
        assert(uqa_engine_open(NULL, UQA_OPEN_MEMORY, NULL, &other) == UQA_ERROR_BUSY);
        assert(other == NULL);
        CHECK(ticks_input(context, text, writer, data));
        assert(uqa_extension_writer_write_text(writer, "extra") < 0);
        return UQA_OK;
    }
    return ticks_input(context, text, writer, data);
}

static uqa_status UQA_CALL propose(const uqa_model_plan *plan, uqa_model_proposals sink, void *data) {
    observations *seen = (observations *)data;
    ++seen->proposals;
    if (seen->reject_plan) {
        (void)uqa_callback_fail(UQA_ERROR_STATE, "planning rejected by fixture");
        return UQA_OK;
    }
    return ticks_propose(plan, sink, data);
}

static uqa_status UQA_CALL estimate(const uqa_model_plan *plan, const uqa_model_access *access,
                                   void *data, uqa_model_work *work) {
    ++((observations *)data)->estimates;
    return ticks_estimate(plan, access, data, work);
}

static uqa_status UQA_CALL properties(const uqa_model_plan *plan, void *data, size_t *key_index) {
    ++((observations *)data)->properties;
    return ticks_properties(plan, data, key_index);
}

static char *read_source(const char *name, size_t *size) {
    const char *file = __FILE__;
    const char *base = file;
    for (const char *p = file; *p; ++p) {
        if (*p == '/' || *p == '\\') base = p + 1;
    }
    char path[4096];
    int length = snprintf(path, sizeof(path), "%.*s%s",
                          (int)(base - file), file, name);
    assert(length > 0 && (size_t)length < sizeof(path));
    FILE *stream = fopen(path, "rb");
    assert(stream && fseek(stream, 0, SEEK_END) == 0);
    long end = ftell(stream);
    assert(end > 0 && fseek(stream, 0, SEEK_SET) == 0);
    *size = (size_t)end;
    char *bytes = (char *)malloc(*size + 1);
    assert(bytes && fread(bytes, 1, *size, stream) == *size && fclose(stream) == 0);
    bytes[*size] = 0;
    return bytes;
}

static void diagnostic(const char *sqlstate, const char *reason) {
    uqa_error error = NULL;
    uqa_string_view state, message;
    CHECK(uqa_error_get_last(&error));
    CHECK(uqa_error_get_sqlstate(error, &state));
    CHECK(uqa_error_get_message(error, &message));
    assert(state.size == strlen(sqlstate) && !memcmp(state.data, sqlstate, state.size));
    if (!reason) return;
    size_t size = strlen(reason);
    for (size_t i = 0; i + size <= message.size; ++i)
        if (!memcmp(message.data + i, reason, size)) return;
    fprintf(stderr, "missing %s in %.*s\n", reason, (int)message.size, message.data);
    abort();
}

#include "test_model_values.h"

static uqa_config configure(observations *seen, model_samples *samples) {
    uqa_config config = NULL;
    uqa_extension_registry registry = NULL, copy = NULL;
    size_t length, size;
    char *manifest = read_source("../../../../examples/extensions/ticks/package.json", &length);
    char *artifact = read_source("../../../../examples/extensions/ticks/ticks.h", &size);
    uqa_extension_package packages[3];
    packages[0] = ticks_package(manifest, length, (const uint8_t *)artifact, size);
    packages[0].user_data = seen;
    packages[0].destroy_user_data = release_data;
    uqa_extension_type type = *packages[0].types;
    uqa_extension_model model = *packages[0].models;
    uqa_model_optimizer optimizer = *model.optimizer;
    type.input = input;
    model.begin = begin;
    model.resume = resume;
    model.destroy = destroy;
    optimizer.propose = propose;
    optimizer.estimate = estimate;
    optimizer.properties = properties;
    model.optimizer = &optimizer;
    packages[0].types = &type;
    packages[0].models = &model;
    memset(&packages[1], 0, sizeof(packages[1]));
    packages[1].manifest = "{}";
    assert(uqa_extension_registry_create(packages, 2, &registry) == UQA_ERROR_INVALID_ARGUMENT);
    uint8_t wrong_digest[32] = {0};
    packages[0].expected_digest = wrong_digest;
    assert(uqa_extension_registry_create(packages, 1, &registry) == UQA_ERROR_INTEGRITY);
    packages[0].expected_digest = NULL;
    type.receive = NULL;
    assert(uqa_extension_registry_create(packages, 1, &registry) == UQA_ERROR_INVALID_ARGUMENT);
    type.receive = ticks_transfer;
    assert(!registry && seen->releases == 0);
    packages[1].manifest =
        "{\"protocol\":1,\"key\":\"org.example.utility\",\"revision\":\"1\","
        "\"extensions\":[{\"name\":\"utility\",\"default_version\":\"1.0\","
        "\"control\":{\"relocatable\":true},\"versions\":[{\"version\":\"1.0\","
        "\"install\":\"CREATE TABLE utility_items(n bigint);\"}]}]}";
    char grid[2048];
    char *source = read_source("test_model_values.h", &size);
    packages[2] = sample_package(samples, grid, sizeof(grid), source, size);
    CHECK(uqa_extension_registry_create(packages, sizeof(packages) / sizeof(packages[0]), &registry));
    free(source);
    free(artifact);
    free(manifest);
    CHECK(uqa_config_create(&config));
    assert(uqa_config_get_extension_registry(config, &copy) == UQA_DONE && !copy);
    CHECK(uqa_config_set_extension_registry(config, registry));
    CHECK(uqa_extension_registry_destroy(&registry));
    CHECK(uqa_config_get_extension_registry(config, &copy));
    CHECK(uqa_config_set_extension_registry(config, NULL));
    CHECK(uqa_config_set_extension_registry(config, copy));
    CHECK(uqa_extension_registry_destroy(&copy));
    assert(!registry && !copy && seen->releases == 0);
    return config;
}

static void verify_payload(uqa_value_view value, int64_t expected) {
    uint8_t bytes[TICKS_WORD];
    ticks_encode(bytes, (uint64_t)expected);
    uqa_extension_value_view tick;
    uqa_type descriptor = NULL;
    uqa_type_kind kind;
    CHECK(uqa_value_get_type(value, &descriptor));
    CHECK(uqa_type_get_kind(descriptor, &kind));
    assert(kind == UQA_TYPE_EXTENSION);
    CHECK(uqa_value_get_extension(value, &tick));
    assert(tick.identity.format == TICKS_FORMAT && tick.payload.size == TICKS_WORD);
    assert(memcmp(tick.payload.data, bytes, sizeof(bytes)) == 0);
}

static void read_item(uqa_engine engine, uqa_result result, int64_t item, int present, int64_t expected) {
    uqa_value key = NULL;
    CHECK(uqa_value_create_int64(item, &key));
    uqa_value_view arguments[] = {key};
    CHECK(uqa_engine_execute_params(engine,
        "SELECT * FROM uqa_data_model.scan('readings','find',$1::bigint)", arguments, 1, result));
    CHECK(uqa_value_destroy(&key));
    uint64_t rows;
    CHECK(uqa_result_get_row_count(result, &rows));
    assert(rows == (uint64_t)present);
    if (present) {
        uqa_value_view value = NULL;
        int64_t returned;
        CHECK(uqa_result_get_value(result, 0, 0, &value));
        CHECK(uqa_value_get_int64(value, &returned));
        assert(returned == item);
        CHECK(uqa_result_get_value(result, 0, 1, &value));
        verify_payload(value, expected);
    }
}

static uqa_status edit(uqa_engine engine, uqa_result result, int64_t item, const char *literal) {
    char sql[256];
    int size = snprintf(sql, sizeof(sql), "CALL uqa_data_model.apply('readings','edit',"
                        "'{\"value\":%s,\"item\":\"%" PRId64 "\"}'::jsonb)", literal, item);
    assert(size > 0 && (size_t)size < sizeof(sql));
    return uqa_engine_execute(engine, sql, result);
}

typedef struct binary_stream {
    uint8_t bytes[1024];
    size_t size, offset;
} binary_stream;

static uqa_status UQA_CALL write_bytes(void *data, const uint8_t *bytes, size_t size, size_t *count) {
    binary_stream *stream = (binary_stream *)data;
    if (size > sizeof(stream->bytes) - stream->size) return UQA_ERROR_RANGE;
    memcpy(stream->bytes + stream->size, bytes, size);
    stream->size += size;
    *count = size;
    return UQA_OK;
}

static uqa_status UQA_CALL read_bytes(void *data, uint8_t *bytes, size_t capacity, size_t *count) {
    binary_stream *stream = (binary_stream *)data;
    size_t remaining = stream->size - stream->offset;
    *count = remaining < capacity ? remaining : capacity;
    memcpy(bytes, stream->bytes + stream->offset, *count);
    stream->offset += *count;
    return UQA_OK;
}

static void json_fields(void) {
    uqa_value object = NULL, field = NULL;
    CHECK(uqa_value_create_json("{\"a\":false,\"\\u0061\":\"9\\u0038\",\"n\":null,\"b\":123}", &object));
    CHECK(uqa_value_create_json_string_field_n(object, "abc", 1, &field));
    CHECK(uqa_value_destroy(&object));
    uqa_string_view text;
    CHECK(uqa_value_get_text(field, &text));
    assert(text.size == 2 && !memcmp(text.data, "98", text.size));
    CHECK(uqa_value_destroy(&field));
    CHECK(uqa_value_create_jsonb("{\"n\":null,\"b\":123}", &object));
    assert(uqa_value_create_json_string_field(object, "missing", &field) == UQA_DONE && !field);
    assert(uqa_value_create_json_string_field(object, "b", &field) == UQA_ERROR_TYPE && !field);
    CHECK(uqa_value_create_json_string_field(object, "n", &field));
    uint8_t is_null;
    CHECK(uqa_value_get_is_null(field, &is_null));
    assert(is_null);
    CHECK(uqa_value_destroy(&object));
    CHECK(uqa_value_destroy(&field));
}

static void codecs(uqa_engine engine, uqa_result result, observations *seen) {
    uqa_value_view value = NULL;
    uqa_value token = NULL;
    uqa_error error = NULL;
    uqa_string_view state;
    CHECK(uqa_engine_execute(engine, "SELECT '-9223372036854775808'::tick", result));
    CHECK(uqa_result_get_value(result, 0, 0, &value));
    verify_payload(value, INT64_MIN);
    CHECK(uqa_value_create_copy(value, &token));
    uqa_extension_value_view original, copied;
    CHECK(uqa_value_get_extension(value, &original));
    CHECK(uqa_value_get_extension(token, &copied));
    assert(!memcmp(original.identity.database, copied.identity.database, sizeof(original.identity.database)));
    assert(!memcmp(original.identity.object_id, copied.identity.object_id, sizeof(original.identity.object_id)));
    uqa_value_view params[] = {token};
    CHECK(uqa_engine_execute_params(engine, "SELECT $1::text, tick_send($1)", params, 1, result));
    CHECK(uqa_value_destroy(&token));
    CHECK(uqa_result_get_value(result, 0, 0, &value));
    uqa_string_view text;
    CHECK(uqa_value_get_text(value, &text));
    assert(text.size == strlen("-9223372036854775808") && !memcmp(text.data, "-9223372036854775808", text.size));
    CHECK(uqa_result_get_value(result, 0, 1, &value));
    uqa_bytes_view bytes;
    CHECK(uqa_value_get_bytes(value, &bytes));
    assert(bytes.size == TICKS_WORD && bytes.data[0] == 128);
    assert(uqa_engine_execute(engine, "SELECT '9223372036854775808'::tick", result) == UQA_ERROR_SQL);
    CHECK(uqa_error_get_last(&error));
    CHECK(uqa_error_get_sqlstate(error, &state));
    assert(state.size == 5 && !memcmp(state.data, "22P02", 5));
    seen->reject_input = 1;
    assert(uqa_engine_execute(engine, "SELECT '11'::tick", result) == UQA_ERROR_SQL);
    diagnostic("22P02", "codec rejected the literal");
    seen->reject_input = 0;
    seen->bad_writer = 1;
    assert(uqa_engine_execute(engine, "SELECT '11'::tick", result) == UQA_ERROR_SQL);
    seen->bad_writer = 0;
    CHECK(uqa_engine_execute(engine, "CREATE TABLE baseline(v tick); "
        "CREATE UNIQUE INDEX ordered_ticks ON baseline(v); INSERT INTO baseline VALUES ('-123')", result));
    binary_stream stream;
    memset(&stream, 0, sizeof(stream));
    uint64_t rows = 0;
    CHECK(uqa_engine_copy_to(engine, "COPY baseline TO STDOUT WITH (FORMAT binary)",
                             write_bytes, NULL, &stream, &rows));
    assert(rows == 1 && stream.size);
    CHECK(uqa_engine_execute(engine, "DELETE FROM baseline", result));
    CHECK(uqa_engine_copy_from(engine, "COPY baseline FROM STDIN WITH (FORMAT binary)",
                               read_bytes, &stream, &rows));
    assert(rows == 1 && stream.offset == stream.size);
}

static uqa_backup_id capture(uqa_engine engine, uqa_backup_repository repository,
                             const uqa_backup_id *parent) {
    uqa_backup_job job = NULL;
    uqa_backup_id id;
    CHECK(uqa_backup_job_create(engine, repository, parent, NULL, &job));
    CHECK(uqa_backup_job_finish(job, &id));
    CHECK(uqa_backup_job_destroy(&job));
    CHECK(uqa_backup_repository_verify(repository, &id));
    return id;
}

static void verify(uqa_engine engine, uqa_result result, int changed) {
    uqa_value_view value = NULL;
    CHECK(uqa_engine_execute(engine, "SELECT v FROM baseline WHERE v = '-123'::tick", result));
    CHECK(uqa_result_get_value(result, 0, 0, &value));
    verify_payload(value, -123);
    read_item(engine, result, 0, 1, changed ? -919 : 7);
    read_item(engine, result, 1, !changed, 7);
    read_item(engine, result, 17, 1, 7);
    read_item(engine, result, INT64_MAX, changed, INT64_MIN);
    if (changed) sample_read(engine, result);
}

static void restore(uqa_engine authority, uqa_config config, uqa_backup_repository repository,
                    const uqa_backup_id *id, const char *name, int changed) {
    char path[4096];
    path_for(path, sizeof(path), name);
    const char *target = test_database_flags() == UQA_OPEN_MEMORY ? NULL : path;
    uqa_restore_job job = NULL;
    uqa_engine engine = NULL;
    uqa_result result = NULL;
    CHECK(uqa_restore_job_create(authority, repository, id, target, test_database_flags(),
                                 config, NULL, &job));
    if (target && changed && config) {
        uqa_restore_id request;
        prepare_restore(job);
        CHECK(uqa_restore_job_get_id(job, &request));
        CHECK(uqa_restore_job_destroy(&job));
        CHECK(uqa_restore_job_resume(authority, repository, &request, target,
                                     test_database_flags(), config, NULL, &job));
    }
    CHECK(uqa_restore_job_finish(&job, &engine));
    CHECK(uqa_result_create(&result));
    verify(engine, result, changed);
    CHECK(uqa_result_destroy(&result));
    CHECK(uqa_engine_close(&engine));
}

int main(void) {
    json_fields();
    observations seen;
    memset(&seen, 0, sizeof(seen));
    model_samples samples = {NULL, NULL, NULL, 0, 0};
    uqa_config config = configure(&seen, &samples);
    uqa_engine engine = NULL, authority = NULL;
    uqa_result result = NULL;
    char path[4096], directory[4096];
    path_for(path, sizeof(path), "readings");
    path_for(directory, sizeof(directory), "repository");
    CHECK(test_database_open_path(path, config, &engine));
    CHECK(uqa_result_create(&result));
    CHECK(uqa_engine_execute(engine, "CREATE EXTENSION utility; INSERT INTO utility_items VALUES(1);"
        "CREATE EXTENSION ticks; CALL uqa_data_model.create_instance('readings','ticks.clock','{}')", result));
    codecs(engine, result, &seen);
    assert(edit(engine, result, 0, "4.2") == UQA_ERROR_SQL);
    seen.reject_begin = UQA_ERROR_INVALID_ARGUMENT;
    assert(edit(engine, result, 0, "\"5\"") == UQA_ERROR_SQL);
    diagnostic("22023", "model rejected the command");
    seen.reject_begin = UQA_ERROR_CANCELLED;
    assert(edit(engine, result, 0, "\"5\"") == UQA_ERROR_SQL);
    diagnostic("57014", NULL);
    seen.reject_begin = UQA_OK;
    seen.bad_begin = 1;
    int before = seen.starts;
    assert(edit(engine, result, 0, "\"5\"") == UQA_ERROR_SQL);
    assert(seen.starts == before + 1 && seen.starts == seen.ends);
    seen.bad_begin = 0;
    seen.bad_step = 1;
    assert(edit(engine, result, 0, "\"5\"") == UQA_ERROR_SQL);
    seen.bad_step = 0;
    read_item(engine, result, 0, 0, 0);
    assert(seen.starts == seen.ends);
    seen.reject_plan = 1;
    assert(uqa_engine_execute(engine, "SELECT * FROM uqa_data_model.scan('readings','find',6::bigint)",
                              result) == UQA_ERROR_SQL);
    seen.reject_plan = 0;
    for (int i = 0; i < 18; ++i) CHECK(edit(engine, result, i, "\"+007\""));
    verify(engine, result, 0);
    assert(seen.point_reads && seen.properties && seen.estimates && seen.proposals);

    uqa_backup_repository repository = NULL;
    CHECK(uqa_backup_repository_create(directory, NULL, NULL, &repository));
    uqa_backup_id parent = capture(engine, repository, NULL);
    const char *upgrade = "CALL uqa_data_model.upgrade_instance('readings',2,'{}')";
    CHECK(uqa_engine_execute(engine, "BEGIN; SAVEPOINT before_upgrade", result));
    CHECK(uqa_engine_execute(engine, upgrade, result));
    read_item(engine, result, 17, 1, 7);
    CHECK(uqa_engine_execute(engine, "ROLLBACK TO before_upgrade; COMMIT", result));
    verify(engine, result, 0);
    CHECK(uqa_engine_execute(engine, upgrade, result));
    assert(seen.migrations == 2);
    sample_install(engine, result, &samples);
    CHECK(edit(engine, result, 0, "\"-919\""));
    CHECK(edit(engine, result, 1, "null"));
    CHECK(edit(engine, result, INT64_MAX, "\"-9223372036854775808\""));
    verify(engine, result, 1);
    uqa_backup_id incremental = capture(engine, repository, &parent);
    uqa_backup_id full = capture(engine, repository, NULL);
    CHECK(uqa_result_destroy(&result));
    if (test_database_flags() != UQA_OPEN_MEMORY) {
        CHECK(uqa_engine_close(&engine));
        assert(test_database_open_path(path, NULL, &engine) < 0 && !engine);
        CHECK(test_database_open_path(path, config, &engine));
        uqa_engine sibling = NULL;
        CHECK(uqa_engine_open_session(engine, &sibling));
        CHECK(uqa_engine_close(&engine));
        engine = sibling;
        CHECK(uqa_result_create(&result));
        verify(engine, result, 1);
        CHECK(uqa_result_destroy(&result));
    }
    CHECK(uqa_engine_open(NULL, UQA_OPEN_MEMORY, NULL, &authority));
    char missing_path[4096];
    path_for(missing_path, sizeof(missing_path), "missing");
    uqa_restore_job missing = NULL;
    uqa_engine rejected = NULL;
    CHECK(uqa_restore_job_create(authority, repository, &incremental,
        test_database_flags() == UQA_OPEN_MEMORY ? NULL : missing_path,
        test_database_flags(), NULL, NULL, &missing));
    assert(uqa_restore_job_finish(&missing, &rejected) < 0 && !rejected);
    CHECK(uqa_restore_job_destroy(&missing));
    restore(authority, config, repository, &parent, "original", 0);
    restore(authority, config, repository, &incremental, "incremental", 1);
    CHECK(uqa_engine_close(&authority));
    CHECK(uqa_config_destroy(&config));
    assert(seen.releases == 0);
    restore(engine, NULL, repository, &full, "full", 1);
    CHECK(uqa_backup_repository_close(&repository));
    CHECK(uqa_engine_close(&engine));
    assert(seen.starts == seen.ends && seen.releases == 1);
    CHECK(uqa_value_destroy(&samples.vector));
    CHECK(uqa_value_destroy(&samples.tensor));
    CHECK(uqa_value_destroy(&samples.empty));
    return 0;
}
