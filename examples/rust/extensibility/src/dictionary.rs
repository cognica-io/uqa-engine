//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An independent single-key dictionary. An equality request can walk the
//! ordered key space or probe one key. Both streams recheck the original key.
mod planning;
use crate::model_support::{configured, field, id, integer, ordered, retain, word, Object, WORD};
use std::{num::NonZeroU32, ops::Bound};
use uqa_core::Value;
use uqa_engine::{
    extensions::{
        models::{
            AccessPath, AccessPathID, Action, Change, Definition, Effect, HostResponse, Invocation,
            ModelCall, ModelControl, ModelError, ModelExport, ModelExportKey, ModelFormat,
            ModelFormatID, ModelImplementation, ModelLimits, ModelOperation, ModelOptimizer,
            ModelResult, OperationEffect, OperationID, OrderedColumn, Read, Section, SectionID,
            SectionKind, Selection,
        },
        PackageManifest, SQLExtension,
    },
    DatabaseStartup, Engine,
};
use uqa_sql::{ColumnType, SQLError};

struct Dictionary;
const EXPORT: ModelExportKey = ModelExportKey(id(1));
const FORMAT: ModelFormatID = ModelFormatID(id(1));
const ITEMS: SectionID = SectionID(id(1));
const FIND: OperationID = OperationID(id(1));
const EDIT: OperationID = OperationID(id(2));
const WALK: AccessPathID = AccessPathID(id(1));
const PROBE: AccessPathID = AccessPathID(id(2));

fn descriptor() -> ModelExport {
    let width = id(u32::try_from(WORD).unwrap());
    let path = |access| AccessPath {
        id: access,
        section: ITEMS,
        ordering: vec![OrderedColumn {
            position: 0,
            descending: false,
            nulls_first: false,
        }],
        required_arguments: vec![0],
        maximum_rows: Some(1),
    };
    let find = ModelOperation {
        id: FIND,
        name: "find".into(),
        arguments: vec![integer("wanted")],
        documents: None,
        effect: OperationEffect::Scan {
            columns: vec![integer("item"), integer("weight")],
            paths: vec![path(WALK), path(PROBE)],
            default_path: WALK,
        },
    };
    let edit = ModelOperation {
        id: EDIT,
        name: "edit".into(),
        arguments: vec![field("edit", &ColumnType::JsonB)],
        documents: None,
        effect: OperationEffect::Command {
            result: integer("changed"),
        },
    };
    ModelExport {
        id: EXPORT,
        name: "weights".into(),
        semantic_revision: "1".into(),
        limits: ModelLimits {
            configuration_bytes: id(64),
            invocation_bytes: id(64 << 10),
            batch_rows: id(64),
            batch_bytes: id(4096),
            steps: id(1_000_000),
        },
        default_format: FORMAT,
        formats: vec![ModelFormat {
            id: FORMAT,
            sections: vec![Section {
                id: ITEMS,
                kind: SectionKind::Entities,
                key_bytes: width,
                value_bytes: width,
            }],
            operations: vec![edit, find],
        }],
        migrations: vec![],
    }
}
pub(crate) fn startup() -> Result<DatabaseStartup, Box<dyn std::error::Error>> {
    let mut extension = SQLExtension::new("inventory", "1.0", "");
    extension.models.push(descriptor());
    let manifest = PackageManifest::new("io.cognica.examples.inventory", "1", vec![extension]);
    configured(
        EXPORT,
        manifest,
        Dictionary,
        concat!(
            include_str!("model_support.rs"),
            include_str!("dictionary.rs"),
            include_str!("dictionary/planning.rs")
        )
        .as_bytes(),
    )
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {}

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Set { item: i64, weight: i64 },
    Remove { item: i64 },
}

enum Task {
    Create,
    Edit {
        replacement: Option<[u8; WORD]>,
        expected: Option<[u8; WORD]>,
        changed: Value,
    },
    Find {
        probe: bool,
        after: Option<[u8; WORD]>,
        cells: [Value; 2],
    },
}

struct Cursor {
    key: [u8; WORD],
    task: Task,
}

impl ModelImplementation for Dictionary {
    fn optimizer(&self) -> Option<&dyn ModelOptimizer> {
        Some(self)
    }
    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        _: &ModelControl,
    ) -> ModelResult<()> {
        serde_json::from_str::<Object<Configuration>>(definition.configuration.get())
            .map_err(|_| ModelError::Invalid("expected empty inventory configuration"))?;
        Ok(())
    }
    fn validate_record(
        &self,
        _: Definition<'_>,
        _: &Section,
        key: &[u8],
        value: &[u8],
        _: &ModelControl,
    ) -> ModelResult<()> {
        word(key)?;
        word(value)?;
        Ok(())
    }
    fn begin(
        &self,
        call: ModelCall<'_>,
        control: &ModelControl,
    ) -> ModelResult<Box<dyn Invocation>> {
        let (key, task) = match (call.action, call.arguments) {
            (Action::Create, []) => ([0; WORD], Task::Create),
            (Action::Apply { operation }, [Value::JsonB(text)]) if operation.id == EDIT => {
                let Object(edit) = serde_json::from_str::<Object<Edit>>(text)
                    .map_err(|_| ModelError::Invalid("invalid inventory edit"))?;
                let (item, replacement) = match edit {
                    Edit::Set { item, weight } => (item, Some(weight.to_be_bytes())),
                    Edit::Remove { item } => (item, None),
                };
                (
                    ordered(item),
                    Task::Edit {
                        replacement,
                        expected: None,
                        changed: Value::Int(0),
                    },
                )
            }
            (
                Action::Scan {
                    operation, access, ..
                },
                [Value::Int(item)],
            ) if operation.id == FIND => {
                let (key, probe) = planning::bind(access, *item)?;
                (
                    key,
                    Task::Find {
                        probe,
                        after: None,
                        cells: [Value::Int(*item), Value::Null],
                    },
                )
            }
            _ => return Err(ModelError::Invalid("invalid inventory request")),
        };
        retain(Cursor { key, task }, control)
    }
}

fn read(selection: Selection<'_>) -> Effect<'_> {
    Effect::Read(Read {
        section: ITEMS,
        selection,
        maximum_rows: NonZeroU32::MIN,
    })
}

impl Invocation for Cursor {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>> {
        match (&mut self.task, response) {
            (Task::Create, HostResponse::Begin) | (Task::Find { .. }, HostResponse::Consumed) => {
                Ok(Effect::Complete(None))
            }
            (Task::Find { probe: false, .. }, HostResponse::Begin) => Ok(read(Selection::Range {
                start: Bound::Unbounded,
                end: Bound::Unbounded,
            })),
            (Task::Find { .. } | Task::Edit { .. }, HostResponse::Begin) => {
                Ok(read(Selection::Key(&self.key)))
            }
            (
                Task::Find {
                    after,
                    cells,
                    probe,
                },
                HostResponse::Page(page),
            ) => {
                if let Some(record) = page.records().first() {
                    let key = word(record.key())?;
                    if key == self.key {
                        cells[1] = Value::Int(i64::from_be_bytes(word(record.value())?));
                        return Ok(Effect::Rows(cells));
                    }
                    if !*probe && key < self.key && page.has_more() {
                        return Ok(read(Selection::Range {
                            start: Bound::Excluded(after.insert(key)),
                            end: Bound::Unbounded,
                        }));
                    }
                }
                Ok(Effect::Complete(None))
            }
            (
                Task::Edit {
                    expected,
                    replacement,
                    changed,
                },
                HostResponse::Page(page),
            ) => {
                *expected = page
                    .records()
                    .first()
                    .map(|entity| word(entity.value()))
                    .transpose()?;
                if expected == replacement {
                    return Ok(Effect::Complete(Some(changed)));
                }
                *changed = Value::Int(1);
                Effect::stage(
                    &[Change::Replace {
                        section: ITEMS,
                        key: &self.key,
                        expected: expected.as_ref().map(<[_; WORD]>::as_slice),
                        replacement: replacement.as_ref().map(<[_; WORD]>::as_slice),
                    }],
                    control,
                )
            }
            (Task::Edit { changed, .. }, HostResponse::Staged) => {
                Ok(Effect::Complete(Some(changed)))
            }
            _ => Err(ModelError::Protocol("unexpected inventory response")),
        }
    }
}

pub(crate) const FIND_ITEM: &str = "SELECT * FROM uqa_data_model.scan('catalogue','find',-8)";

pub(crate) fn run(db: &Engine) -> Result<(), SQLError> {
    for command in [
        "CREATE EXTENSION inventory",
        "CALL uqa_data_model.create_instance('catalogue','inventory.weights','{}')",
        r#"CALL uqa_data_model.apply('catalogue','edit','{"action":"set","item":-8,"weight":48}')"#,
    ] {
        db.sql(command, &[])?;
    }
    assert_eq!(db.sql(FIND_ITEM, &[])?.rows[0]["weight"], Value::Int(48));
    Ok(())
}
