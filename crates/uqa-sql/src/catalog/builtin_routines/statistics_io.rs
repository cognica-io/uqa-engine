//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 statistics type identities and their `pg_proc` entries are one declaration.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};
use crate::{
    ast::{ExpressionPseudoType, StatisticsKind},
    catalog::{operators::OperandType, type_metadata::PgTypeRoutineOids},
};

macro_rules! statistics_types {
    ($($kind:ident => ($name:literal, $oid:literal, $input:literal, $output:literal, $receive:literal, $send:literal)),+ $(,)?) => {
        impl StatisticsKind {
            pub const fn type_name(self) -> &'static str {
                match self {$( Self::$kind => $name, )+}
            }

            pub fn from_type_name(name:&str)->Option<Self>{
                match name {$( $name=>Some(Self::$kind), )+ _=>None }
            }

            pub const fn type_oid(self) -> i64 {
                match self {$( Self::$kind => $oid, )+}
            }

            pub(crate) const fn routines(self) -> PgTypeRoutineOids {
                match self {$( Self::$kind => PgTypeRoutineOids::new($input,$output,$receive,$send), )+}
            }
            pub(crate) const fn input_routine(self) -> BuiltinRoutineCatalogEntry {
                match self {$(Self::$kind => strict_scalar($input,concat!($name,"_in"),&[ExpressionPseudoType::CString as i64],$oid,"i",false),)+}
            }

            pub(crate) const fn output_routine(self) -> BuiltinRoutineCatalogEntry {
                match self {$(Self::$kind => strict_scalar($output,concat!($name,"_out"),&[$oid],ExpressionPseudoType::CString as i64,"i",false),)+}
            }

            pub(crate) const fn send_routine(self) -> BuiltinRoutineCatalogEntry {
                match self {$(Self::$kind => strict_scalar($send,concat!($name,"_send"),&[$oid],OperandType::Bytea as i64,"s",false),)+}
            }
        }
        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry]=&[$(
            StatisticsKind::$kind.input_routine(),
            StatisticsKind::$kind.output_routine(),
            strict_scalar($receive,concat!($name,"_recv"),&[2281],$oid,"s",false),
            StatisticsKind::$kind.send_routine(),
        )+ crate::catalog::record_function::CatalogRecord::MCVListItems.entry()];
    };
}

statistics_types! {
    NDistinct => ("pg_ndistinct",3361,3355,3356,3357,3358),
    Dependencies => ("pg_dependencies",3402,3404,3405,3406,3407),
    MCV => ("pg_mcv_list",5017,5018,5019,5020,5021),
}
