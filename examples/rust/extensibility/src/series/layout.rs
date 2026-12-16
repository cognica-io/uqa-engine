//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable IDs live with the descriptor. Storage sections have independent
//! identities even when they use the same byte widths.
use super::{NonZeroU32, MODEL};
use uqa_engine::extensions::models::{
    AccessPath, AccessPathID, FieldDomain, ModelExport, ModelField, ModelFormat, ModelFormatID,
    ModelLimits, ModelMigration, ModelOperation, OperationEffect, OperationID, OrderedColumn,
    Section, SectionID, SectionKind,
};
use uqa_sql::{catalog::type_metadata::pg_type_oid, ColumnType};

const fn id(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap()
}
pub(super) const ORIGINAL: ModelFormatID = ModelFormatID(id(1));
pub(super) const QUALITY: ModelFormatID = ModelFormatID(id(2));
pub(super) const SAMPLES: SectionID = SectionID(id(1));
pub(super) const TIMES: SectionID = SectionID(id(2));
pub(super) const VALUES: SectionID = SectionID(id(3));
pub(super) const TOTAL: SectionID = SectionID(id(4));
pub(super) const APPEND: OperationID = OperationID(id(1));
pub(super) const DELETE: OperationID = OperationID(id(2));
pub(super) const RANGE: OperationID = OperationID(id(3));
pub(super) const BY_VALUE: OperationID = OperationID(id(4));
pub(super) const COUNT: OperationID = OperationID(id(5));

fn field(name: &str, ty: &ColumnType) -> ModelField {
    ModelField {
        name: name.into(),
        domain: FieldDomain::Builtin(u32::try_from(pg_type_oid(ty)).unwrap()),
        nullable: false,
    }
}
fn integer(name: &str) -> ModelField {
    field(name, &ColumnType::BigInteger)
}

fn command(operation: OperationID, name: &str) -> ModelOperation {
    ModelOperation {
        id: operation,
        name: name.into(),
        arguments: vec![field("batch", &ColumnType::JsonB)],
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
    let mut arguments = vec![integer("series_id"), integer("start_ns"), integer("end_ns")];
    if operation == BY_VALUE {
        arguments.extend(["lower", "upper"].map(|n| field(n, &ColumnType::DoublePrecision)));
    }
    let mut columns = vec![
        integer("series_id"),
        integer("timestamp_ns"),
        integer("sequence"),
        field("value", &ColumnType::DoublePrecision),
    ];
    if format == QUALITY {
        columns.push(ModelField {
            nullable: true,
            ..integer("quality")
        });
    }
    let paths = vec![
        path(SAMPLES, arguments.len(), &[0, 1, 2]),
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
            section(VALUES, SectionKind::Index, super::codec::VALUE_KEY_BYTES, 1),
            section(TOTAL, SectionKind::Counter, 1, size_of::<i64>()),
        ],
        operations: vec![
            command(APPEND, "append"),
            command(DELETE, "delete_samples"),
            scan(RANGE, "range", number),
            scan(BY_VALUE, "by_value", number),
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
            batch_bytes: id(64 << 10),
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
