//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Range-table addresses and column permissions for a stored SELECT.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::sync::Arc;

use super::super::select::native_discriminant;
use super::schema::ExpressionSchema;
use super::{ColumnType, Field, Node, SQLError};
use crate::ast::{CompositeTypeReference, FromClause};
use crate::catalog::security::rights::Privilege;
use crate::expr::composites::{physical_row_fields, CompositeTypeDescriptor};
use crate::plan::SourcePlan;
use crate::RowSchema;
use uqa_core::memory::ProductionControl;

pub struct StoredRangeRelation {
    pub row_type: CompositeTypeReference,
    pub descriptor: Arc<CompositeTypeDescriptor>,
    pub kind: crate::catalog::resolution::RelationKind,
    pub partitioned: bool,
}

pub trait ExpressionRelations {
    fn range_relation(&self, reference: &str) -> Result<StoredRangeRelation, SQLError>;
}

mod joins;
mod namespace;

#[derive(Clone, Copy)]
struct Address {
    range: usize,
    number: i64,
    syntax: Option<(i64, i64)>,
}

impl Address {
    fn new(range: usize, number: i64) -> Self {
        Self {
            range,
            number,
            syntax: None,
        }
    }
}

struct Range {
    public: RowSchema,
    lookup: RowSchema,
    addresses: Vec<Address>,
    row_type: ColumnType,
    origin: Origin,
    nulling: Vec<i64>,
    entry: Node,
}

enum Origin {
    Relation {
        oid: u32,
        inherited: bool,
        selected: RefCell<BTreeSet<i64>>,
    },
    Join {
        children: [usize; 2],
    },
}

#[derive(Clone)]
struct Qualifier {
    name: String,
    range: usize,
    using_columns: Option<usize>,
}

pub(super) struct FromItem {
    index: usize,
    first: usize,
    qualifiers: Vec<Qualifier>,
    tree: Option<Node>,
}

pub(super) struct RangeScope<'a> {
    parent: &'a dyn ExpressionSchema,
    local: RowSchema,
    addresses: Vec<Address>,
    qualifiers: Vec<Qualifier>,
    ranges: Vec<Range>,
    from: Vec<FromItem>,
    permissions: i64,
    pub(super) has_aggregates: Cell<bool>,
    pub(super) has_join_sublinks: bool,
}

pub(super) trait RangeSource {
    fn collect(
        &self,
        frame: &mut RangeScope<'_>,
        encoder: &super::Encoder<'_>,
        catalog: &dyn ExpressionRelations,
        items: &mut Vec<FromItem>,
    ) -> Result<(), SQLError>;
}

macro_rules! range_source {
    ($source:ty) => {
        impl RangeSource for $source {
            fn collect(
                &self,
                frame: &mut RangeScope<'_>,
                encoder: &super::Encoder<'_>,
                catalog: &dyn ExpressionRelations,
                items: &mut Vec<FromItem>,
            ) -> Result<(), SQLError> {
                match self {
                    Self::Table {
                        name,
                        qualifier,
                        alias,
                        column_aliases,
                        bound_columns,
                        include_descendants,
                        ..
                    } => {
                        items.push(frame.table(
                            catalog.range_relation(name)?,
                            alias.as_deref().unwrap_or(qualifier),
                            alias.is_some(),
                            column_aliases,
                            bound_columns.as_deref(),
                            *include_descendants,
                        )?);
                    }
                    Self::Join {
                        left,
                        right,
                        comma: true,
                        ..
                    } => {
                        left.collect(frame, encoder, catalog, items)?;
                        right.collect(frame, encoder, catalog, items)?;
                    }
                    Self::Join {
                        left,
                        right,
                        kind,
                        on,
                        using,
                        natural,
                        alias,
                        column_aliases,
                        ..
                    } => {
                        let mut inputs = Vec::with_capacity(2);
                        left.collect(frame, encoder, catalog, &mut inputs)?;
                        right.collect(frame, encoder, catalog, &mut inputs)?;
                        let inputs = inputs.try_into().map_err(|_| {
                            super::super::invalid("expected two explicit join operands")
                        })?;
                        items.push(frame.join(
                            inputs,
                            joins::Declaration {
                                kind: *kind,
                                on: on.as_ref().map(joins::Condition::from),
                                using: using.as_ref(),
                                natural: *natural,
                                alias: alias.as_deref(),
                                column_aliases,
                            },
                            encoder,
                        )?);
                    }
                    _ => return Err(SQLError::Unsupported("catalog subquery FROM item".into())),
                };
                Ok(())
            }
        }
    };
}

range_source!(FromClause);
range_source!(SourcePlan);

impl<'a> RangeScope<'a> {
    pub(super) fn new<T: RangeSource>(
        encoder: &super::Encoder<'a>,
        source: Option<&T>,
    ) -> Result<Self, SQLError> {
        let mut frame = Self {
            parent: encoder.context.schema,
            local: RowSchema::default(),
            addresses: Vec::new(),
            ranges: Vec::new(),
            qualifiers: Vec::new(),
            from: Vec::new(),
            permissions: 0,
            has_aggregates: Cell::new(false),
            has_join_sublinks: false,
        };
        if let Some(source) = source {
            let mut items = Vec::new();
            let catalog = encoder.relations.ok_or_else(|| {
                SQLError::Unsupported("catalog relation descriptors are unavailable".into())
            })?;
            source.collect(&mut frame, encoder, catalog, &mut items)?;
            frame.expose(&items);
            frame.from = items;
        }
        Ok(frame)
    }

    fn expose(&mut self, items: &[FromItem]) {
        self.addresses.clear();
        self.qualifiers.clear();
        self.local = RowSchema::default();
        for (position, item) in items.iter().enumerate() {
            let range = &self.ranges[item.index];
            self.local = if position == 0 {
                range.lookup.clone()
            } else {
                RowSchema::join(&self.local, &range.lookup, [])
            };
            self.addresses.extend_from_slice(&range.addresses);
            self.qualifiers.extend_from_slice(&item.qualifiers);
        }
    }

    fn table(
        &mut self,
        relation: StoredRangeRelation,
        name: &str,
        explicit_alias: bool,
        aliases: &[String],
        bound: Option<&[String]>,
        inherited: bool,
    ) -> Result<FromItem, SQLError> {
        let descriptor = &relation.descriptor;
        if descriptor.relation_oid != relation.row_type.relation_oid
            || descriptor.type_oid != relation.row_type.oid
        {
            return Err(super::super::invalid(
                "range descriptor has a different relation identity",
            ));
        }
        let control = ProductionControl::uncontrolled();
        let base = RowSchema::with_column_metadata(
            Some(name),
            descriptor
                .attributes
                .iter()
                .map(|a| (a.name.clone(), Some(a.ty.clone()), a.collation_oid)),
        );
        let selected = crate::semantics::bound_source_schema(&base, bound)?;
        let renamed = crate::binding::alias_table_schema(&selected, name, aliases, &control)?;
        let row_type = ColumnType::Composite(relation.row_type);
        let index = self.ranges.len();
        let numbers = selected
            .columns()
            .iter()
            .map(|name| {
                descriptor
                    .attribute(name)
                    .map(|(_, attr)| attr.number)
                    .ok_or_else(|| SQLError::UnknownColumn(name.clone()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut addresses: Vec<_> = numbers
            .iter()
            .map(|number| Address::new(index, i64::from(*number)))
            .collect();
        let (alias, exposed) =
            physical_aliases(descriptor, name, explicit_alias, aliases, &numbers)?;
        let public = renamed.with_relation_row_type(name, row_type.clone())?;
        let lookup = if relation.kind.has_system_columns() {
            table_lookup_with_system_columns(index, name, &public, &mut addresses)
        } else {
            public.clone()
        };
        let oid = descriptor.relation_oid;
        self.permissions += 1;
        let entry = Node::new(
            "RANGETBLENTRY",
            [
                ("alias", alias),
                ("eref", exposed),
                (
                    "rtekind",
                    native_discriminant(pg_query::protobuf::RteKind::RteRelation),
                ),
                ("relid", i64::from(oid).into()),
                ("inh", inherited.into()),
                (
                    "relkind",
                    Field::Atom(relation.kind.catalog_code(relation.partitioned).into()),
                ),
                (
                    "rellockmode",
                    i64::from(pg_query::LockMode::AccessShareLock as i32).into(),
                ),
                ("perminfoindex", self.permissions.into()),
                ("tablesample", Field::Null),
                ("lateral", false.into()),
                ("inFromCl", true.into()),
                ("securityQuals", Field::Null),
            ],
        );
        self.ranges.push(Range {
            public,
            lookup,
            addresses,
            row_type,
            entry,
            nulling: Vec::new(),
            origin: Origin::Relation {
                oid,
                inherited,
                selected: RefCell::default(),
            },
        });
        Ok(FromItem {
            first: index,
            index,
            qualifiers: vec![Qualifier {
                name: name.to_owned(),
                range: index,
                using_columns: None,
            }],
            tree: Some(Node::new(
                "RANGETBLREF",
                [("rtindex", ordinal(index)?.into())],
            )),
        })
    }

    pub(super) fn into_nodes(self) -> Result<(Field, Field, Field), SQLError> {
        let mut entries = Vec::with_capacity(self.ranges.len());
        let mut permissions = Vec::new();
        for range in self.ranges {
            entries.push(range.entry.into());
            if let Origin::Relation {
                oid,
                inherited,
                selected,
            } = range.origin
            {
                let selected = selected
                    .into_inner()
                    .into_iter()
                    .map(crate::schema::columns::permission_bit);
                permissions.push(
                    Node::new(
                        "RTEPERMISSIONINFO",
                        [
                            ("relid", i64::from(oid).into()),
                            ("inh", inherited.into()),
                            ("requiredPerms", (Privilege::Select as i64).into()),
                            ("checkAsUser", 0.into()),
                            ("selectedCols", bitmap(selected)),
                            ("insertedCols", bitmap([])),
                            ("updatedCols", bitmap([])),
                        ],
                    )
                    .into(),
                );
            }
        }
        let from = self
            .from
            .into_iter()
            .map(|item| {
                item.tree.map(Field::from).ok_or_else(|| {
                    super::super::invalid("stored join requires the analyzed ON expression")
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok((
            super::rows::node_list(entries),
            super::rows::node_list(permissions),
            super::rows::node_list(from),
        ))
    }
}

fn ordinal(index: usize) -> Result<i64, SQLError> {
    i64::try_from(index + 1).map_err(|_| super::super::invalid("range index overflow"))
}

pub(super) fn bitmap(bits: impl IntoIterator<Item = i64>) -> Field {
    Field::List(
        std::iter::once(Field::Atom("b".into()))
            .chain(bits.into_iter().map(Field::from))
            .collect(),
    )
}

fn table_lookup_with_system_columns(
    index: usize,
    name: &str,
    public: &RowSchema,
    addresses: &mut Vec<Address>,
) -> RowSchema {
    let metadata =
        crate::schema::columns::SYSTEM_ATTRIBUTES
            .iter()
            .filter_map(|&(number, field, kind)| {
                let ty = crate::catalog::type_metadata::builtin_scalar_type(kind as u32)?;
                addresses.push(Address::new(index, i64::from(number)));
                Some((field.to_owned(), Some(ty.clone()), None))
            });
    RowSchema::join(
        public,
        &RowSchema::with_column_metadata(Some(name), metadata),
        [],
    )
}

fn physical_aliases(
    descriptor: &CompositeTypeDescriptor,
    name: &str,
    explicit: bool,
    aliases: &[String],
    numbers: &[i16],
) -> Result<(Field, Field), SQLError> {
    let mut exposed: Vec<String> = physical_row_fields(
        descriptor.physical_width(),
        descriptor
            .attributes
            .iter()
            .map(|column| (column.number, column.name.clone())),
    )
    .map(Option::unwrap_or_default)
    .collect();
    let mut supplied = Vec::new();
    for (alias, number) in aliases.iter().zip(numbers) {
        let position = usize::try_from(*number - 1)
            .map_err(|_| super::super::invalid("invalid physical attribute"))?;
        supplied.resize(position + 1, String::new());
        supplied[position].clone_from(alias);
        exposed[position].clone_from(alias);
    }
    let alias = if explicit {
        alias_node(name, supplied)
    } else {
        Field::Null
    };
    Ok((alias, alias_node(name, exposed)))
}

fn alias_node(name: &str, columns: Vec<String>) -> Field {
    Node::new(
        "ALIAS",
        [
            ("aliasname", Field::String(name.into())),
            (
                "colnames",
                super::rows::node_list(columns.into_iter().map(Field::StringValue).collect()),
            ),
        ],
    )
    .into()
}
