//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog-defined result shapes. No package code runs during discovery.
use super::procedures::local_name;
use crate::{
    ast::{FunctionBinding, FunctionDispatch},
    ColumnType, SQLError,
};
use serde::{Deserialize, Serialize};
use uqa_core::{
    memory::{Produced, ProductionControl},
    RelationName,
};

macro_rules! reports {
    ($($variant:ident => $name:literal { $($column:ident: $ty:ident),+ $(,)? }),+ $(,)?) => {
        #[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
        pub enum ModelReport { $($variant),+ }

        impl ModelReport {
            fn resolve(name: &str) -> Option<Self> {
                let local = local_name(name)?;
                $(if local == RelationName::decoded($name) {return Some(Self::$variant);})+
                None
            }

            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }

            pub const fn columns(self) -> (&'static [&'static str], &'static [ColumnType]) {
                match self {
                    $(Self::$variant => {
                        const NAMES: &[&str] = &[$(stringify!($column)),+];
                        const TYPES: &[ColumnType] = &[$(ColumnType::$ty),+];
                        (NAMES, TYPES)
                    }),+
                }
            }
        }
    }
}

reports! {
    Statistics => "statistics" {
        instance_oid: Oid, statistics_generation: Bytea, section_id: BigInteger,
        record_count: BigInteger, key_bytes: BigInteger, value_bytes: BigInteger,
    },
    Instances => "instances" {
        instance_oid: Oid, instance_id: Bytea, schema_oid: Oid, instance_name: Text,
        owner_oid: Oid, extension_oid: Oid, model_id: BigInteger, model_name: Text,
        format_id: BigInteger, schema_generation: Bytea, index_generation: Bytea,
        storage_generation: Bytea,
    },
    Operations => "operations" {
        instance_oid: Oid, operation_id: BigInteger, operation_name: Text,
        kind: Text, argument_count: BigInteger, path_count: BigInteger,
        document_population: Text, document_mapping: Text,
    },
}

impl ModelReport {
    pub fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        match binding {
            Some(binding) => match binding.dispatch {
                Some(FunctionDispatch::ModelReport(operation)) => Some(operation),
                _ => None,
            },
            None => Self::resolve(name),
        }
    }

    pub fn check_arguments(count: usize) -> Result<(), SQLError> {
        if count == 0 {
            return Ok(());
        }
        Err(SQLError::Routine {
            sqlstate: "42883".into(),
            message: "data model catalog functions take no arguments".into(),
        })
    }

    pub(crate) fn select(
        name: &str,
        count: usize,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<FunctionBinding>>, SQLError> {
        let Some(report) = Self::resolve(name) else {
            return Ok(None);
        };
        Self::check_arguments(count)?;
        let (mut binding, memory) =
            FunctionBinding::builtin_by_name_with_control(name, None, control)?.into_parts();
        binding.dispatch = Some(FunctionDispatch::ModelReport(report));
        Ok(Some(control.finish(binding, memory)?))
    }
}
