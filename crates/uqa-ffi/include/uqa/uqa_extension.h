/*
 * Unified Query Algebra
 *
 * Copyright (c) 2023-2026 Cognica, Inc.
 */

#ifndef UQA_UQA_EXTENSION_H
#define UQA_UQA_EXTENSION_H

#include <uqa/uqa.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct uqa_extension_registry_t *uqa_extension_registry;
typedef struct uqa_extension_writer_t *uqa_extension_writer;
typedef struct uqa_model_step_t *uqa_model_step;
typedef struct uqa_model_proposals_t *uqa_model_proposals;

/* The storage identity is local to a database and a type incarnation.
 * The payload excludes the engine's framing. A view borrows its value. */
typedef struct uqa_extension_identity {
    uint8_t database[16];
    uint8_t object_id[16];
    uint32_t format;
} uqa_extension_identity;

typedef struct uqa_extension_value_view {
    uqa_extension_identity identity;
    uqa_bytes_view payload;
} uqa_extension_value_view;

UQA_API uqa_status UQA_CALL uqa_value_get_extension(
    uqa_value_view value, uqa_extension_value_view *out);

typedef struct uqa_extension_type_context {
    uqa_extension_identity identity;
    int32_t typmod;
    uint8_t has_typmod;
} uqa_extension_type_context;

typedef uqa_status (UQA_CALL *uqa_extension_validate_fn)(
    const uqa_extension_type_context *context, uqa_bytes_view bytes, void *user_data);
typedef uqa_status (UQA_CALL *uqa_extension_input_fn)(
    const uqa_extension_type_context *context, uqa_string_view text,
    uqa_extension_writer writer, void *user_data);
typedef uqa_status (UQA_CALL *uqa_extension_convert_fn)(
    const uqa_extension_type_context *context, uqa_bytes_view bytes,
    uqa_extension_writer writer, void *user_data);

typedef struct uqa_extension_type {
    uint32_t id;
    uqa_extension_validate_fn validate;
    uqa_extension_input_fn input;
    uqa_extension_convert_fn output;
    uqa_extension_convert_fn receive;
    uqa_extension_convert_fn send;
} uqa_extension_type;

/* Writes append and copy immediately. Use text for output and bytes for
 * input, receive and send. A failed write invalidates the invocation. */
UQA_API uqa_status UQA_CALL uqa_extension_writer_write_bytes(
    uqa_extension_writer writer, const uint8_t *data, size_t size);
UQA_API uqa_status UQA_CALL uqa_extension_writer_write_text(
    uqa_extension_writer writer, const char *text);
UQA_API uqa_status UQA_CALL uqa_extension_writer_write_text_n(
    uqa_extension_writer writer, const char *text, size_t size);

typedef struct uqa_model_definition {
    uint32_t format;
    uqa_string_view configuration;
} uqa_model_definition;

typedef struct uqa_model_limits {
    uint32_t configuration_bytes;
    uint32_t invocation_bytes;
    uint32_t batch_rows;
    uint32_t batch_bytes;
    uint32_t steps;
} uqa_model_limits;

#define UQA_MODEL_ARGUMENT_KNOWN      UINT32_C(1)
#define UQA_MODEL_ARGUMENT_PARAMETER  UINT32_C(2)
#define UQA_MODEL_ARGUMENT_OUTER      UINT32_C(3)
#define UQA_MODEL_ARGUMENT_EXPRESSION UINT32_C(4)

/* Exactly one of builtin_oid and export_id identifies the declared domain.
 * Known SQL NULL has a value handle. Unbound planning slots have none. */
typedef struct uqa_model_argument {
    uint32_t kind;
    uint32_t builtin_oid;
    uint32_t export_id;
    uqa_value_view value;
} uqa_model_argument;

#define UQA_MODEL_PREDICATE_NONE      UINT32_C(0)
#define UQA_MODEL_PREDICATE_EQUAL     UINT32_C(1)
#define UQA_MODEL_PREDICATE_HALF_OPEN UINT32_C(2)

/* column, first and last are zero-based positions. Equal uses first.
 * A half-open interval uses first as the lower and last as the upper bound. */
typedef struct uqa_model_predicate {
    uint32_t kind;
    uint32_t rule;
    uint32_t column;
    uint32_t first;
    uint32_t last;
} uqa_model_predicate;

typedef struct uqa_model_access {
    uint32_t path;
    uint32_t revision;
    uqa_model_predicate predicate;
    uqa_bytes_view payload;
} uqa_model_access;

#define UQA_MODEL_CREATE  UINT32_C(1)
#define UQA_MODEL_SCAN    UINT32_C(2)
#define UQA_MODEL_APPLY   UINT32_C(3)
#define UQA_MODEL_MIGRATE UINT32_C(4)

typedef struct uqa_model_call {
    uqa_model_definition definition;
    uqa_model_limits limits;
    uint32_t kind;
    uint32_t operation;
    const uqa_model_argument *arguments;
    size_t argument_count;
    uqa_model_access access;
    uint8_t documents;
    uqa_model_definition source;
} uqa_model_call;

typedef struct uqa_model_record {
    uqa_bytes_view key;
    uqa_bytes_view value;
} uqa_model_record;

#define UQA_MODEL_BEGIN    UINT32_C(1)
#define UQA_MODEL_PAGE     UINT32_C(2)
#define UQA_MODEL_STAGED   UINT32_C(3)
#define UQA_MODEL_CONSUMED UINT32_C(4)

typedef struct uqa_model_response {
    uint32_t kind;
    const uqa_model_record *records;
    size_t record_count;
    uint8_t more;
} uqa_model_response;

typedef struct uqa_model_bound {
    uqa_bytes_view key;
    uint8_t inclusive;
} uqa_model_bound;

/* Set value for an ordinary SQL value (including a typed NULL). To return
 * a package payload instead, set value to NULL and fill the other fields.
 * The engine binds the installed identity and invokes the declared validator. */
typedef struct uqa_model_cell {
    uqa_value_view value;
    uint32_t export_id;
    uint32_t format;
    uqa_bytes_view payload;
} uqa_model_cell;

/* Each resume produces exactly one effect. Multiple replace/counter calls
 * form one batch. Inputs are copied before return. NULL bounds are unbounded.
 * A NULL expected/replacement denotes absence. A non-NULL view can be empty.
 * Emit rows as one flat row-major array. Complete with a result for apply
 * and NULL otherwise. A failed submission invalidates the entire step. */
UQA_API uqa_status UQA_CALL uqa_model_step_read_key(
    uqa_model_step step, uint32_t section, const uint8_t *key, size_t size);
UQA_API uqa_status UQA_CALL uqa_model_step_read_range(
    uqa_model_step step, uint32_t section, const uqa_model_bound *lower,
    const uqa_model_bound *upper, uint32_t maximum_rows);
UQA_API uqa_status UQA_CALL uqa_model_step_replace(
    uqa_model_step step, uint32_t section, const uint8_t *key, size_t size,
    const uqa_bytes_view *expected, const uqa_bytes_view *replacement);
UQA_API uqa_status UQA_CALL uqa_model_step_counter(
    uqa_model_step step, uint32_t section, const uint8_t *key, size_t size, int64_t delta);
UQA_API uqa_status UQA_CALL uqa_model_step_emit_rows(
    uqa_model_step step, const uqa_model_cell *cells, size_t count);
UQA_API uqa_status UQA_CALL uqa_model_step_emit_documents(
    uqa_model_step step, const uint64_t *ids, size_t count);
UQA_API uqa_status UQA_CALL uqa_model_step_complete(
    uqa_model_step step, const uqa_model_cell *result);

typedef struct uqa_model_order {
    uint32_t position;
    uint8_t descending;
    uint8_t nulls_first;
} uqa_model_order;

typedef struct uqa_model_statistics {
    uint32_t section;
    int64_t records;
    int64_t key_bytes;
    int64_t value_bytes;
} uqa_model_statistics;

typedef struct uqa_model_cost_units {
    double sequential_row;
    double indexed_row;
    double predicate;
    double output;
    double sort;
} uqa_model_cost_units;

typedef struct uqa_model_plan {
    uqa_model_definition definition;
    uint32_t model;
    uint32_t operation;
    uint32_t oid;
    uint8_t object_id[16];
    uint8_t schema_generation[16];
    uint8_t contract[32];
    uint8_t artifact[32];
    uint8_t storage_generation[16];
    uint8_t index_generation[16];
    uint8_t statistics_generation[16];
    const uqa_model_argument *arguments;
    size_t argument_count;
    const uqa_model_order *order;
    size_t order_count;
    const uqa_model_statistics *statistics;
    size_t statistics_count;
    uqa_model_cost_units units;
} uqa_model_plan;

typedef struct uqa_model_work {
    uint64_t startup;
    uint64_t candidates;
    uint64_t rows;
    uint64_t decoded_bytes;
    uint64_t comparisons;
    uint64_t memory_bytes;
    uint64_t spill_bytes;
    uint64_t rescan_startup;
} uqa_model_work;

typedef struct uqa_model_key {
    const uint32_t *positions;
    size_t count;
} uqa_model_key;

/* Properties selects a zero-based declared key, or returns UQA_DONE for
 * no guarantee. Proposals are synchronous and preserve residual predicates.
 * Estimates are work counts. The engine owns cost arithmetic and selection. */
typedef uqa_status (UQA_CALL *uqa_model_properties_fn)(
    const uqa_model_plan *plan, void *user_data, size_t *key_index);
typedef uqa_status (UQA_CALL *uqa_model_propose_fn)(
    const uqa_model_plan *plan, uqa_model_proposals proposals, void *user_data);
typedef uqa_status (UQA_CALL *uqa_model_estimate_fn)(
    const uqa_model_plan *plan, const uqa_model_access *access,
    void *user_data, uqa_model_work *work);

typedef struct uqa_model_optimizer {
    uqa_model_propose_fn propose;
    uqa_model_estimate_fn estimate;
    uqa_model_properties_fn properties;
    const uqa_model_key *keys;
    size_t key_count;
} uqa_model_optimizer;

UQA_API uqa_status UQA_CALL uqa_model_proposals_emit(
    uqa_model_proposals proposals, const uqa_model_access *access);

typedef uqa_status (UQA_CALL *uqa_model_configuration_fn)(
    const uqa_model_definition *definition, void *user_data);
typedef uqa_status (UQA_CALL *uqa_model_record_fn)(
    const uqa_model_definition *definition, uint32_t section,
    const uqa_model_record *record, void *user_data);
typedef uqa_status (UQA_CALL *uqa_model_begin_fn)(
    const uqa_model_call *call, void *user_data, void **state);
typedef uqa_status (UQA_CALL *uqa_model_resume_fn)(
    uqa_model_step step, const uqa_model_response *response,
    void *state, void *user_data);
typedef uqa_status (UQA_CALL *uqa_model_destroy_fn)(void *state, void *user_data);

typedef struct uqa_extension_model {
    uint32_t id;
    uqa_model_configuration_fn configuration;
    uqa_model_record_fn record;
    uqa_model_begin_fn begin;
    uqa_model_resume_fn resume;
    uqa_model_destroy_fn destroy;
    const uqa_model_optimizer *optimizer;
} uqa_extension_model;

/* Zero-initialize this descriptor. manifest_size zero selects NUL termination.
 * expected_digest is NULL or points to a 32-byte canonical SHA-256 digest.
 * For executable hooks provide the implementation's nonempty artifact bytes.
 * SQL-only packages use just the manifest and optional digest. */
typedef struct uqa_extension_package {
    const char *manifest;
    size_t manifest_size;
    const uint8_t *expected_digest;
    const uint8_t *artifact;
    size_t artifact_size;
    const uqa_extension_type *types;
    size_t type_count;
    const uqa_extension_model *models;
    size_t model_count;
    void *user_data;
    uqa_user_data_destroy_fn destroy_user_data;
} uqa_extension_package;

/* Creation checks the whole collection, including forward dependencies.
 * Descriptors and artifact bytes need only live through create. On success
 * the registry owns each executable package's user_data until the last
 * registry, configuration, engine, job or retained resource releases it.
 * On failure all user_data stays with the caller. Callback code must stay
 * loaded until destruction. Callbacks may run on concurrent workers. One
 * model state moves between workers serially and is destroyed exactly once
 * when begin returns UQA_OK, even if a helper failed or a cursor stops
 * early. On any other return the host owns cleanup.
 * Callback arguments, views, writers and sinks expire on return. Do not
 * reenter the engine or let exceptions or longjmp cross the ABI. Return
 * UQA_OK or a negative status. uqa_callback_fail retains a diagnostic.
 * The config getter returns an owned registry or UQA_DONE if unset.
 * The setter retains a registry and accepts NULL to restore defaults. */
UQA_API uqa_status UQA_CALL uqa_extension_registry_create(
    const uqa_extension_package *packages, size_t count, uqa_extension_registry *out);
UQA_API uqa_status UQA_CALL uqa_extension_registry_destroy(uqa_extension_registry *registry);
UQA_API uqa_status UQA_CALL uqa_config_set_extension_registry(
    uqa_config config, uqa_extension_registry registry);
UQA_API uqa_status UQA_CALL uqa_config_get_extension_registry(
    uqa_config config, uqa_extension_registry *out);

#ifdef __cplusplus
}
#endif

#endif /* UQA_UQA_EXTENSION_H */
