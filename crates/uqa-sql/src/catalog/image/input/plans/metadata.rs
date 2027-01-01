//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query-local metadata retains the original wire order and admitted scalar owners.

use super::super::{expressions::payload, scalars::References};
use super::{invalid, retirement::Pending, Fields, Input, PlanMemory, SQLError};
use crate::{
    ast::{
        CTEMaterialization, FrameExclusion, FrameMode, FunctionBinding, JoinKind, JoinUsing,
        LockStrength, LockWait, LockingClause, NullsOrder, OperatorJoinRelations, OverridingKind,
        Quantifier, ReturningAliases, SetOpKind,
    },
    plan::{
        AccessPathPlan, ComputePlan, JoinExecutionStrategy, OrderPlan, ProjectionPlan,
        TableFunctionPlan,
    },
    ColumnIdentity, ColumnType,
};
use std::cmp::Ordering;
use uqa_core::memory::{OwnedSet, ProductionControl};

macro_rules! enum_field {
    ($method:ident, $ty:ident, $($tag:literal => $variant:ident),+ $(,)?) => {
        enum_field!(pub(super) $method, $ty, $($tag => $variant),+);
    };
    ($visibility:vis $method:ident, $ty:ident, $($tag:literal => $variant:ident),+ $(,)?) => {
        impl Fields<'_> {
            $visibility async fn $method(&mut self) -> Result<$ty, SQLError> {
                match self.binary.array::<1>().await?[0] {
                    $($tag => Ok($ty::$variant),)+
                    _ => Err(invalid(stringify!($ty))),
                }
            }
        }
        impl Input<'_> {
            $visibility fn $method(&mut self) -> Result<$ty, SQLError> {
                self.fields(async |mut input| input.$method().await)
            }
        }
    };
}
enum_field!(plan_nulls, NullsOrder, 0 => First, 1 => Last);
enum_field!(pub(in super::super) plan_quantifier, Quantifier, 0 => Any, 1 => All);
enum_field!(plan_set_kind, SetOpKind, 0 => Union, 1 => Intersect, 2 => Except);
enum_field!(plan_materialization, CTEMaterialization, 0 => Default, 1 => Materialized, 2 => NotMaterialized);
enum_field!(plan_join_kind, JoinKind, 0 => Inner, 1 => Left, 2 => Right, 3 => Full, 4 => Cross);
enum_field!(plan_frame_mode, FrameMode, 0 => Rows, 1 => Range, 2 => Groups);
enum_field!(plan_exclusion, FrameExclusion, 0 => NoOthers, 1 => CurrentRow, 2 => Group, 3 => Ties);
enum_field!(plan_lock_strength, LockStrength, 0 => ForKeyShare, 1 => ForShare, 2 => ForNoKeyUpdate, 3 => ForUpdate);
enum_field!(plan_lock_wait, LockWait, 0 => Block, 1 => SkipLocked, 2 => NoWait);
enum_field!(plan_overriding_kind, OverridingKind, 0 => SystemValue, 1 => UserValue);
enum_field!(plan_compute, ComputePlan, 0 => Project, 1 => Aggregate, 2 => Window);

macro_rules! input_fields {
    ($input:ident, $read:ident $(, $async:ident)?) => {
        impl $input<'_> {
            pub(super) $($async)? fn plan_texts(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<Vec<String>, SQLError> {
                input_list!($read, self, memory, |input, memory| {
                    $read!(input.plan_text(memory))
                })
            }

            pub(super) $($async)? fn plan_optional_count(&mut self) -> Result<Option<usize>, SQLError> {
                if $read!(self.flag())? {
                    Ok(Some($read!(self.binary.count())?))
                } else {
                    Ok(None)
                }
            }

            pub(super) $($async)? fn plan_optional_texts(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<Option<Vec<String>>, SQLError> {
                if $read!(self.flag())? {
                    Ok(Some($read!(self.plan_texts(memory))?))
                } else {
                    Ok(None)
                }
            }

            pub(super) $($async)? fn plan_binding(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<Option<FunctionBinding>, SQLError> {
                if !$read!(self.flag())? {
                    return Ok(None);
                }
                if $read!(self.header(super::super::super::FUNCTION_BINDING))? != 1 {
                    return Err(invalid("query function binding count"));
                }
                Ok(Some(payload(
                    $read!(self.function_binding())?,
                    memory,
                )))
            }

            pub(super) $($async)? fn plan_optional_type(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<Option<ColumnType>, SQLError> {
                if $read!(self.flag())? {
                    Ok(Some(payload($read!(self.column_type())?, memory)))
                } else {
                    Ok(None)
                }
            }

            pub(super) $($async)? fn plan_overriding(&mut self) -> Result<Option<OverridingKind>, SQLError> {
                if $read!(self.flag())? {
                    Ok(Some($read!(self.plan_overriding_kind())?))
                } else {
                    Ok(None)
                }
            }

            pub(super) $($async)? fn plan_optional_nulls(&mut self) -> Result<Option<NullsOrder>, SQLError> {
                if $read!(self.flag())? {
                    Ok(Some($read!(self.plan_nulls())?))
                } else {
                    Ok(None)
                }
            }

            pub(super) $($async)? fn plan_relations(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<Option<OperatorJoinRelations>, SQLError> {
                if !$read!(self.flag())? {
                    return Ok(None);
                }
                Ok(Some(OperatorJoinRelations {
                    left: $read!(self.plan_text(memory))?,
                    right: $read!(self.plan_text(memory))?,
                }))
            }

            pub(super) $($async)? fn plan_using(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<Option<JoinUsing>, SQLError> {
                if !$read!(self.flag())? {
                    return Ok(None);
                }
                Ok(Some(JoinUsing {
                    columns: $read!(self.plan_texts(memory))?,
                    alias: $read!(self.plan_optional_text(memory))?,
                }))
            }

            pub(super) $($async)? fn plan_returning_aliases(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<ReturningAliases, SQLError> {
                Ok(ReturningAliases {
                    old: $read!(self.plan_text(memory))?,
                    new: $read!(self.plan_text(memory))?,
                    old_explicit: $read!(self.flag())?,
                    new_explicit: $read!(self.flag())?,
                })
            }

            pub(super) $($async)? fn plan_access(&mut self) -> Result<AccessPathPlan, SQLError> {
                match $read!(self.binary.array::<1>())?[0] {
                    0 => Ok(AccessPathPlan::Row),
                    1 => Ok(AccessPathPlan::OperatorTree {
                        score_limit_pushdown: $read!(self.flag())?,
                    }),
                    2 => Ok(AccessPathPlan::Hybrid),
                    3 => Ok(AccessPathPlan::Sequential),
                    4 => Ok(AccessPathPlan::Bitmap),
                    _ => Err(invalid("query access path")),
                }
            }

            pub(super) $($async)? fn plan_strategy(&mut self) -> Result<JoinExecutionStrategy, SQLError> {
                match $read!(self.binary.array::<1>())?[0] {
                    0 => Ok(JoinExecutionStrategy::Auto),
                    1 => Ok(JoinExecutionStrategy::Hash),
                    2 => Ok(JoinExecutionStrategy::IndexNestedLoop {
                        inner_column: u16::try_from($read!(self.binary.count())?)
                            .map_err(|_| invalid("index join column position"))?,
                    }),
                    3 => Ok(JoinExecutionStrategy::HashBuildLeft),
                    4 => Ok(JoinExecutionStrategy::NestedLoop {
                        unique_column: $read!(self.plan_optional_count())?
                            .map(u16::try_from)
                            .transpose()
                            .map_err(|_| invalid("nested loop key position"))?,
                    }),
                    5 => Ok(JoinExecutionStrategy::Merge {
                        ordered_column: u16::try_from($read!(self.binary.count())?)
                            .map_err(|_| invalid("merge join key position"))?,
                    }),
                    _ => Err(invalid("join execution strategy")),
                }
            }

            pub(super) $($async)? fn plan_locking(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<Vec<LockingClause>, SQLError> {
                input_list!($read, self, memory, |input, memory| {
                    {
                        Ok(LockingClause {
problem: None,
                            strength: $read!(input.plan_lock_strength())?,
                            wait: $read!(input.plan_lock_wait())?,
                            relations: $read!(input.plan_texts(memory))?,
                        })
                    }
                })
            }

            pub(super) $($async)? fn plan_projections(
                &mut self,
                memory: &mut PlanMemory,
                references: &mut References,
            ) -> Result<Pending<Vec<ProjectionPlan>>, SQLError> {
                plan_scalar_list!($read, self, memory, |input, memory| {
                    {
                        let expr = $read!(input.plan_scalar(memory, references))?;
                        let alias = $read!(input.plan_optional_text(memory))?;
                        Ok(Pending::new(ProjectionPlan {
                            expr: expr.take(),
                            alias,
                        }))
                    }
                })
            }

            pub(super) $($async)? fn plan_orders(
                &mut self,
                memory: &mut PlanMemory,
                references: &mut References,
            ) -> Result<Pending<Vec<OrderPlan>>, SQLError> {
                plan_scalar_list!($read, self, memory, |input, memory| {
                    {
                        let expr = $read!(input.plan_scalar(memory, references))?;
                        let descending = $read!(input.flag())?;
                        let nulls = $read!(input.plan_optional_nulls())?;
                        Ok(Pending::new(OrderPlan {
                            expr: expr.take(),
                            descending,
                            nulls,
                        }))
                    }
                })
            }

            pub(super) $($async)? fn plan_functions(
                &mut self,
                memory: &mut PlanMemory,
                references: &mut References,
            ) -> Result<Pending<Vec<TableFunctionPlan>>, SQLError> {
                plan_scalar_list!($read, self, memory, |input, memory| {
                    {
                        let name = $read!(input.plan_text(memory))?;
                        let binding = $read!(input.plan_binding(memory))?;
                        let output_name = $read!(input.plan_text(memory))?;
                        let relations = $read!(input.plan_relations(memory))?;
                        let args = $read!(input.plan_scalars(memory, references))?;
                        let column_aliases = $read!(input.plan_texts(memory))?;
                        let column_types = $read!(input.plan_texts(memory))?;
                        Ok(Pending::new(TableFunctionPlan {
                            name: name.into(),
                            binding,
                            output_name,
                            relations,
                            args: args.take(),
                            column_aliases,
                            column_types,
                        }))
                    }
                })
            }

            $($async)? fn plan_column(&mut self, memory: &mut PlanMemory) -> Result<ColumnIdentity, SQLError> {
                let qualifier = $read!(self.optional_text())?;
                let column = $read!(self.binary.text())?;
                let control = ProductionControl::new(
                    self.binary.memory,
                    self.binary.cancellation,
                    self.binary.cancellation,
                );
                let (value, lease) =
                    ColumnIdentity::from_parts_with_control(qualifier.as_deref(), &column, &control)?
                        .into_parts();
                memory.absorb(lease.expect("controlled column identity"));
                Ok(value)
            }

            $($async)? fn plan_column_order(
                &mut self,
                left: &ColumnIdentity,
                right: &ColumnIdentity,
            ) -> Result<Ordering, SQLError> {
                let qualifier = match (left.qualifier(), right.qualifier()) {
                    (None, None) => Ordering::Equal,
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (Some(left), Some(right)) => $read!(self.compare_text(left, right))?,
                };
                if qualifier == Ordering::Equal {
                    $read!(self.compare_text(left.column(), right.column()))
                } else {
                    Ok(qualifier)
                }
            }

            pub(super) $($async)? fn plan_columns(
                &mut self,
                memory: &mut PlanMemory,
            ) -> Result<OwnedSet<ColumnIdentity>, SQLError> {
                let count = $read!(self.binary.count())?;
                let mut result = OwnedSet::new();
                let mut previous = None;
                for _ in 0..count {
                    memory.grow(OwnedSet::<ColumnIdentity>::entry_bytes())?;
                    let value = $read!(self.plan_column(memory))?;
                    if let Some(prior) = &previous {
                        if $read!(self.plan_column_order(prior, &value))? != Ordering::Less {
                            return Err(invalid("query column order"));
                        }
                    }
                    if let Some(prior) = previous.replace(value) {
                        result.insert(prior);
                    }
                }
                if let Some(last) = previous {
                    result.insert(last);
                }
                Ok(result)
            }
        }
    };
}

input_fields!(Input, read_field);
input_fields!(Fields, await_field, async);
