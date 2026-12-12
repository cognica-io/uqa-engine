//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cumulative statistics settings. The validation table and the typed values share their definitions.

use super::definition::{EnumOption, ParameterKind};

macro_rules! statistics_setting {
    ($type:ident, $name:literal, $default:ident, $($variant:ident => $choice:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub enum $type { $($variant,)+ }

        impl $type {
            pub const NAME: &'static str = $name;
            pub const KIND: ParameterKind = ParameterKind::Enum {
                boot: Self::$default as u8,
                options: &[$(EnumOption::listed($choice, Self::$variant as u8)),+],
            };

            /// Decode the canonical value retained after SQL parameter validation.
            pub fn from_setting(value: Option<&str>) -> Self {
                match value {
                    None => Self::$default,
                    $(Some($choice) => Self::$variant,)+
                    Some(_) => unreachable!("statistics settings must have passed validation"),
                }
            }
        }
    };
}

statistics_setting!(StatisticsFetch, "stats_fetch_consistency", Cache,
    None => "none",
    Cache => "cache",
    Snapshot => "snapshot",
);

statistics_setting!(FunctionTracking, "track_functions", None,
    None => "none",
    Procedural => "pl",
    All => "all",
);

impl FunctionTracking {
    pub fn tracks(self, language: &crate::catalog::languages::RoutineLanguage) -> bool {
        use crate::catalog::languages::RoutineLanguage;
        match language {
            RoutineLanguage::Internal | RoutineLanguage::Unresolved(_) => false,
            RoutineLanguage::C | RoutineLanguage::SQL => self == Self::All,
            RoutineLanguage::PLpgSQL => self != Self::None,
        }
    }
}
