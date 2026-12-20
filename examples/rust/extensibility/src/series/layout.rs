//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable IDs live with the descriptor. Storage sections have independent
//! identities even when they use the same byte widths.
use super::MODEL;
use crate::model_support::{field, id, integer};
use uqa_engine::extensions::models::{
    AccessPath, AccessPathID, FieldDomain, ModelExport, ModelField, ModelFormat, ModelFormatID,
    ModelLimits, ModelMigration, ModelOperation, OperationEffect, OperationID, OrderedColumn,
    Section, SectionID, SectionKind,
};
use uqa_sql::ColumnType;

pub(super) const ORIGINAL: ModelFormatID = ModelFormatID(id(1));
pub(super) const QUALITY: ModelFormatID = ModelFormatID(id(2));
pub(super) const EXACT: ModelFormatID = ModelFormatID(id(3));
pub(super) const BATCH_BYTES: u32 = 64 << 10;

pub(super) const SAMPLES: SectionID = SectionID(id(1));
pub(super) const ENTITY_KEY: &[u32] = &[0, 1, 2];
pub(super) const TIMES: SectionID = SectionID(id(2));
pub(super) const VALUES: SectionID = SectionID(id(3));
pub(super) const TOTAL: SectionID = SectionID(id(4));
pub(super) const APPEND: OperationID = OperationID(id(1));
pub(super) const DELETE: OperationID = OperationID(id(2));
pub(super) const RANGE: OperationID = OperationID(id(3));
pub(super) const BY_VALUE: OperationID = OperationID(id(4));
pub(super) const COUNT: OperationID = OperationID(id(5));
pub(super) const WINDOW: OperationID = OperationID(id(6));

fn command(operation: OperationID, name: &str) -> ModelOperation {
    ModelOperation {
        id: operation,
        name: name.into(),
        arguments: vec![field("batch", &ColumnType::JSONB)],
        effect: OperationEffect::Command {
            result: integer("changed"),
        },
        documents: None,
    }
}

fn path(section: SectionID, arguments: usize, order: &[u32]) -> AccessPath {
    AccessPath {
        id: AccessPathID(section.0),
        section,
        ordering: order
            .iter()
            .map(|&position| OrderedColumn {
                position,
                descending: false,
                nulls_first: false,
            })
            .collect(),
        required_arguments: (0..u32::try_from(arguments).unwrap()).collect(),
        maximum_rows: (section == TOTAL).then_some(1),
    }
}

fn scan(operation: OperationID, name: &str, format: ModelFormatID) -> ModelOperation {
    let value = |name: &str| {
        if format == EXACT {
            ModelField {
                name: name.into(),
                domain: FieldDomain::Export(crate::rational::TYPE),
                nullable: false,
            }
        } else {
            field(name, &ColumnType::DoublePrecision)
        }
    };
    let mut arguments = Vec::new();
    if operation != WINDOW {
        arguments.push(integer("series_id"));
    }
    arguments.extend([integer("start_ns"), integer("end_ns")]);
    if matches!(operation, BY_VALUE | WINDOW) {
        arguments.extend(["lower", "upper"].map(value));
    }
    let mut columns = vec![
        integer("series_id"),
        integer("timestamp_ns"),
        integer("sequence"),
        value("value"),
    ];
    if format != ORIGINAL {
        columns.push(ModelField {
            nullable: true,
            ..integer("quality")
        });
    }
    let paths = vec![
        path(SAMPLES, arguments.len(), ENTITY_KEY),
        path(TIMES, arguments.len(), &[1, 0, 2]),
        path(VALUES, arguments.len(), &[3, 0, 1, 2]),
    ];
    let selected = if operation == BY_VALUE {
        VALUES
    } else {
        SAMPLES
    };
    ModelOperation {
        id: operation,
        name: name.into(),
        arguments,
        effect: OperationEffect::Scan {
            columns,
            paths,
            default_path: AccessPathID(selected.0),
        },
        documents: None,
    }
}

fn format(number: ModelFormatID) -> ModelFormat {
    let section = |section, kind, key, value| Section {
        id: section,
        kind,
        key_bytes: id(u32::try_from(key).unwrap()),
        value_bytes: id(u32::try_from(value).unwrap()),
    };
    let count = path(TOTAL, 0, &[]);
    ModelFormat {
        id: number,
        sections: vec![
            section(
                SAMPLES,
                SectionKind::Entities,
                super::codec::KEY_BYTES,
                super::codec::payload_width(number),
            ),
            section(TIMES, SectionKind::Index, super::codec::KEY_BYTES, 1),
            section(
                VALUES,
                SectionKind::Index,
                super::codec::value_key_width(number),
                1,
            ),
            section(TOTAL, SectionKind::Counter, 1, size_of::<i64>()),
        ],
        operations: vec![
            command(APPEND, "append"),
            command(DELETE, "delete_samples"),
            scan(RANGE, "range", number),
            scan(BY_VALUE, "by_value", number),
            scan(WINDOW, "window", number),
            ModelOperation {
                id: COUNT,
                name: "count_samples".into(),
                arguments: vec![],
                effect: OperationEffect::Scan {
                    columns: vec![integer("total")],
                    default_path: count.id,
                    paths: vec![count],
                },
                documents: None,
            },
        ],
    }
}

pub(super) fn descriptor() -> ModelExport {
    ModelExport {
        id: MODEL,
        name: "samples".into(),
        semantic_revision: "1".into(),
        limits: ModelLimits {
            configuration_bytes: id(1024),
            invocation_bytes: id(4 << 20),
            batch_rows: id(128),
            batch_bytes: id(BATCH_BYTES),
            steps: id(8_000_000),
        },
        default_format: ORIGINAL,
        formats: vec![format(ORIGINAL), format(QUALITY)],
        migrations: vec![ModelMigration {
            from: ORIGINAL,
            to: QUALITY,
        }],
    }
}

pub(crate) fn rational_descriptor() -> ModelExport {
    let mut model = descriptor();
    model.formats.push(format(EXACT));
    model
        .migrations
        .extend([ORIGINAL, QUALITY].map(|from| ModelMigration { from, to: EXACT }));
    model
}
