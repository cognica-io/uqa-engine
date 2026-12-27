//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};

/// The selectable multivariate kinds, in catalog order. Expressions also collect their own univariate statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatisticsKind {
    NDistinct,
    Dependencies,
    MCV,
}

impl StatisticsKind {
    pub const ALL: [Self; 3] = [Self::NDistinct, Self::Dependencies, Self::MCV];

    pub const fn name(self) -> &'static str {
        match self {
            Self::NDistinct => "ndistinct",
            Self::Dependencies => "dependencies",
            Self::MCV => "mcv",
        }
    }

    pub const fn code(self) -> char {
        match self {
            Self::NDistinct => 'd',
            Self::Dependencies => 'f',
            Self::MCV => 'm',
        }
    }
}

use crate::catalog::type_metadata::PgTypeRoutineOids;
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

            pub const fn routines(self) -> PgTypeRoutineOids {
                match self {$( Self::$kind => PgTypeRoutineOids::new($input,$output,$receive,$send), )+}
            }

            pub const fn argument_types(self) -> &'static [i64] {
      match self { $( Self::$kind => &[$oid], )+ }
    }
    pub const fn routine_names(self) -> [&'static str; 4] {
                match self {$( Self::$kind => [concat!($name,"_in"),concat!($name,"_out"),concat!($name,"_recv"),concat!($name,"_send")], )+}
            }
        }
    };
}

statistics_types! {
    NDistinct => ("pg_ndistinct",3361,3355,3356,3357,3358),
    Dependencies => ("pg_dependencies",3402,3404,3405,3406,3407),
    MCV => ("pg_mcv_list",5017,5018,5019,5020,5021),
}
