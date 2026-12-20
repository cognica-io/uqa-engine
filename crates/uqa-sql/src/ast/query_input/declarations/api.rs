//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Input, InputError, Native, Stored, Values};
use crate::{
    ast::{CreateFunction, Statement},
    SQLError,
};
use uqa_core::{
    memory::{MemoryBudget, Produced},
    CancellationToken,
};

fn read<T: Stored>(text: &str, values: &Values<'_>) -> Result<Produced<T>, InputError> {
    read_at_depth(text, uqa_core::json::SERDE_RECURSION_LIMIT, values)
}

fn read_at_depth<T: Stored>(
    text: &str,
    depth: usize,
    values: &Values<'_>,
) -> Result<Produced<T>, InputError> {
    let mut input = Input::with_depth(text, values.control(), depth);
    let token = input.next()?;
    let result: Native<T> = input.stored(token, values)?;
    input.end()?;
    Ok(result.into())
}

macro_rules! projected_entry {
    ($ty:ty) => {
        impl $ty {
            /// Reconstruct an already decoded generic declaration without reparsing its physical JSON. Work, allocation and both cancellation scopes belong to the caller; typed diagnostics retain their original unlocated messages.
            pub async fn from_projected_json_with_work<
                W: uqa_core::json::JsonReadWork<Error = uqa_core::json::JsonReadError>,
            >(
                value: uqa_core::json::JsonValue<'_>,
                control: &uqa_core::memory::ProductionControl<'_>,
                work: &mut W,
                protocol: uqa_core::json::JsonScalarProtocol,
            ) -> Result<Produced<Self>, uqa_core::json::JsonInputError> {
                let input = crate::ast::query_input::projected::Input {
                    value,
                    control: *control,
                    protocol,
                    buffered: false,
                };
                input.run::<Self, _>(work)?.await.map(Into::into)
            }
        }
    };
}

macro_rules! entry {
    ($ty:ty) => {
        projected_entry!($ty);
        impl $ty {
            /// Construct native stored syntax under the original allocation and cancellation owners, without executing or semantically binding it.
            pub fn from_stored_json(
                text: &str,
                memory: &MemoryBudget,
                original: &CancellationToken,
                invoking: &CancellationToken,
            ) -> Result<Produced<Self>, SQLError> {
                Ok(read(
                    text,
                    &Values {
                        memory,
                        original,
                        invoking,
                    },
                )?)
            }

            /// Construct native stored syntax without an external allocation or cancellation scope.
            pub fn from_stored_json_uncontrolled(text: &str) -> Result<Self, SQLError> {
                Self::from_stored_json_uncontrolled_at_depth(
                    text,
                    uqa_core::json::SERDE_RECURSION_LIMIT,
                )
            }

            pub(crate) fn from_stored_json_uncontrolled_at_depth(
                text: &str,
                depth: usize,
            ) -> Result<Self, SQLError> {
                let memory = MemoryBudget::new(usize::MAX);
                let token = CancellationToken::new();
                Ok(read_at_depth::<Self>(
                    text,
                    depth,
                    &Values {
                        memory: &memory,
                        original: &token,
                        invoking: &token,
                    },
                )?
                .into_parts()
                .0)
            }
        }
    };
}
entry!(Statement);
entry!(CreateFunction);
entry!(crate::ast::CreateDomain);
entry!(crate::ast::CreateTrigger);
entry!(crate::ast::CreateRule);
projected_entry!(crate::ast::ColumnDef);
entry!(crate::ast::TableCheck);
projected_entry!(crate::catalog::row_security::StoredRowPolicy);

impl Statement {
    /// Construct a vector of stored statements without an external allocation or cancellation scope.
    pub fn vec_from_stored_json_uncontrolled(text: &str) -> Result<Vec<Self>, SQLError> {
        let memory = MemoryBudget::new(usize::MAX);
        let token = CancellationToken::new();
        Ok(read::<Vec<Self>>(
            text,
            &Values {
                memory: &memory,
                original: &token,
                invoking: &token,
            },
        )?
        .into_parts()
        .0)
    }
}

impl CreateFunction {
    /// Consume prepared native authority in this declaration's original field order. Its allocations must belong to the supplied control. Nested declarations retain ordinary stored authority semantics.
    pub async fn from_projected_json_with_authority<
        W: uqa_core::json::JsonReadWork<Error = uqa_core::json::JsonReadError>,
    >(
        value: uqa_core::json::JsonValue<'_>,
        authority: Produced<crate::routines::security::binding::BoundRoutineAuthority>,
        control: &uqa_core::memory::ProductionControl<'_>,
        work: &mut W,
        protocol: uqa_core::json::JsonScalarProtocol,
    ) -> Result<Produced<Self>, uqa_core::json::JsonInputError> {
        use crate::ast::query_input::projected;
        let input = projected::Input {
            value,
            control: *control,
            protocol,
            buffered: false,
        };
        projected::run_with(
            input,
            Some(authority),
            work,
            super::definitions::projected_function,
        )?
        .await
        .map(Into::into)
    }
}

macro_rules! catalog_payload {
    ($ty:ty) => {
        impl $ty {
            pub(crate) fn decode_record(
                text: &str,
                memory: &MemoryBudget,
                original: &CancellationToken,
                invoking: &CancellationToken,
            ) -> Result<Produced<Self>, SQLError> {
                Ok(read(
                    text,
                    &Values {
                        memory,
                        original,
                        invoking,
                    },
                )?)
            }
        }
    };
}
catalog_payload!(crate::catalog::extensions::StoredExtension);
catalog_payload!(crate::catalog::extensions::StoredModelInstance);
catalog_payload!(crate::catalog::extensions::StoredModelStatistics);
catalog_payload!(crate::catalog::publications::StoredPublication);
catalog_payload!(crate::catalog::subscriptions::StoredSubscription);
