//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One declaration supplies the procedure's OUT arguments and the view's row descriptor.

use crate::catalog::builtin_routines::BuiltinRoutineIdentity;
use crate::ColumnType;

pub struct Fields<T = &'static [ColumnType]> {
    pub routine: BuiltinRoutineIdentity,
    pub names: &'static [&'static str],
    pub types: T,
    pub oids: &'static [i64],
    pub modes: &'static [&'static str],
}

pub(in crate::catalog) fn column_types<const N: usize>(oids: [i64; N]) -> [ColumnType; N] {
    use crate::catalog::type_metadata;
    use uqa_core::memory::ProductionControl;
    oids.map(|oid| {
        type_metadata::builtin_routine_type_with_control(
            u32::try_from(oid).expect("bootstrap type OID"),
            &ProductionControl::uncontrolled(),
        )
        .expect("bootstrap field type")
        .expect("known catalog type")
        .into_uncontrolled()
        .expect("static field type")
    })
}

macro_rules! record {
    (from_oids $oid:literal, $function:literal $(, in ($($arg:literal => $input:ident),+))?; $($name:literal => $operand:ident),+ $(,)?) => {{
        use $crate::catalog::{builtin_routines::BuiltinRoutineIdentity, operators::OperandType, record_function::fields};
        const NAMES: &[&str] = &[$($($arg,)+)? $($name),+];
        const OIDS: &[i64] = &[$($(OperandType::$input as i64,)+)? $(OperandType::$operand as i64),+];
        const OUTPUT: &[i64] = &[$(OperandType::$operand as i64),+];
        const INPUTS: usize = NAMES.len() - OUTPUT.len();
        const MODES: [&str; NAMES.len()] = {
            let mut modes = ["o"; NAMES.len()];
            let mut i = 0;
            while i < INPUTS {
                modes[i] = "i";
                i += 1;
            }
            modes
        };
        static TYPES: std::sync::LazyLock<[$crate::ColumnType;OUTPUT.len()]> =
            std::sync::LazyLock::new(|| fields::column_types([$(OperandType::$operand as i64),+]));
        fields::Fields {
            routine: BuiltinRoutineIdentity { oid:$oid, name:$function, kind:'f', argument_types:OIDS.split_at(INPUTS).0 },
            names:NAMES, oids:OIDS, modes:&MODES, types: || &*TYPES,
        }
    }};
    ($oid:literal, $function:literal; $($name:literal => $ty:ident($operand:ident)),+ $(,)?) => {{
        use $crate::catalog::{builtin_routines::BuiltinRoutineIdentity, operators::OperandType};
        const NAMES: &[&str] = &[$($name),+];
        $crate::catalog::record_function::fields::Fields {
            routine: BuiltinRoutineIdentity { oid: $oid, name: $function, kind: 'f', argument_types: &[] },
            names: NAMES,
            types: &[$($crate::ColumnType::$ty),+],
            oids: &[$(OperandType::$operand as i64),+],
            modes: &["o"; NAMES.len()],
        }
    }};
}
pub(in crate::catalog) use record;

pub const REPLICATION_ORIGIN_STATUS: Fields = record!(6014, "pg_show_replication_origin_status";
    "local_id" => Oid(Oid),
    "external_id" => Text(Text),
    "remote_lsn" => LogSequenceNumber(LogSequenceNumber),
    "local_lsn" => LogSequenceNumber(LogSequenceNumber),
);

pub const ACTIVE_IO: Fields = record!(6399, "pg_get_aios";
    "pid" => Integer(Int4),
    "io_id" => Integer(Int4),
    "io_generation" => BigInteger(Int8),
    "state" => Text(Text),
    "operation" => Text(Text),
    "off" => BigInteger(Int8),
    "length" => BigInteger(Int8),
    "target" => Text(Text),
    "handle_data_len" => SmallInteger(Int2),
    "raw_result" => Integer(Int4),
    "result" => Text(Text),
    "target_desc" => Text(Text),
    "f_sync" => Boolean(Bool),
    "f_localmem" => Boolean(Bool),
    "f_buffered" => Boolean(Bool),
);

macro_rules! report {
    ($name:ident, $kind:ident, $oid:literal, $sql:literal, [$($arg:expr => $input:ident),* $(,)?],
     [$($field:ident => $label:literal: $ty:ident($operand:ident)),+ $(,)?]
     $(, [$($visible:ident),+ $(,)?])?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $kind { $($field,)+ }

        impl $kind {
            pub const OUTPUT: &'static [Self] = &[$(Self::$field,)+];
            $(pub const VIEW: &'static [Self] = &[$(Self::$visible,)+];)?

            pub const fn name(self) -> &'static str {
                match self { $(Self::$field => $label,)+ }
            }

            pub const fn column_type(self) -> $crate::ColumnType {
                match self { $(Self::$field => $crate::ColumnType::$ty,)+ }
            }
        }

        $crate::catalog::record_function::fields::report!(@fields $name,$oid,$sql,[$($arg => $input),*],
            [$($field => $label: $ty($operand)),+]);
    };
    (@fields $name:ident, $oid:literal, $sql:literal, [$($arg:expr => $input:ident),* $(,)?],
     [$($field:ident => $label:literal: $ty:ident($operand:ident)),+ $(,)?]) => {
        pub(in crate::catalog) const $name: $crate::catalog::record_function::fields::Fields = {
            use $crate::catalog::{builtin_routines::BuiltinRoutineIdentity, operators::OperandType, record_function::fields::Fields};
            const INPUT: &[i64] = &[$(OperandType::$input as i64),*];
            const NAMES: &[&str] = &[ $($arg,)* $($label,)+];
            const MODES: [&str; NAMES.len()] = {
                let mut modes = ["o"; NAMES.len()];
                let mut i = 0;
                while i < INPUT.len() { modes[i] = "i"; i+=1; }
                modes
            };
            Fields {
                routine: BuiltinRoutineIdentity { oid: $oid, name: $sql, kind: 'f', argument_types: INPUT },
                names: NAMES,
                types: &[$($crate::ColumnType::$ty,)+],
                oids: &[$(OperandType::$input as i64,)* $(OperandType::$operand as i64,)+],
                modes: &MODES,
            }
        };
    };
}

pub(in crate::catalog) use report;

pub(super) const AVAILABLE_EXTENSIONS: Fields = record!(3082,"pg_available_extensions";
    "name"=>Name(Name),"default_version"=>Text(Text),"comment"=>Text(Text),
);

pub(super) const AVAILABLE_VERSIONS: Fields<fn() -> &'static [ColumnType]> = {
    use crate::catalog::operators::OperandType;
    const OIDS: [i64; 8] = [
        OperandType::Name as i64,
        OperandType::Text as i64,
        OperandType::Bool as i64,
        OperandType::Bool as i64,
        OperandType::Bool as i64,
        OperandType::Name as i64,
        crate::catalog::type_metadata::NAME_ARRAY_OID,
        OperandType::Text as i64,
    ];
    static TYPES: std::sync::LazyLock<[ColumnType; OIDS.len()]> =
        std::sync::LazyLock::new(|| column_types(OIDS));
    Fields {
        routine: BuiltinRoutineIdentity {
            oid: 3083,
            name: "pg_available_extension_versions",
            kind: 'f',
            argument_types: &[],
        },
        names: &[
            "name",
            "version",
            "superuser",
            "trusted",
            "relocatable",
            "schema",
            "requires",
            "comment",
        ],
        types: || &*TYPES,
        oids: &OIDS,
        modes: &["o"; OIDS.len()],
    }
};

report!(@fields UPDATE_PATHS,3084,"pg_extension_update_paths",["name"=>Name],
    [Source=>"source":Text(Text),Target=>"target":Text(Text),Path=>"path":Text(Text)]);

pub(super) const IDENTIFY_OBJECT: Fields<fn() -> &'static [ColumnType]> = record!(
    from_oids 3839, "pg_identify_object", in ("classid" => Oid, "objid" => Oid, "objsubid" => Int4);
    "type" => Text, "schema" => Text, "name" => Text, "identity" => Text,
);
pub(super) const IDENTIFY_ADDRESS: Fields<fn() -> &'static [ColumnType]> = record!(
    from_oids 3382, "pg_identify_object_as_address", in ("classid" => Oid, "objid" => Oid, "objsubid" => Int4);
    "type" => Text, "object_names" => TextArray, "object_args" => TextArray,
);
pub(super) const GET_ADDRESS: Fields<fn() -> &'static [ColumnType]> = record!(
    from_oids 3954, "pg_get_object_address", in ("type" => Text, "object_names" => TextArray, "object_args" => TextArray);
    "classid" => Oid, "objid" => Oid, "objsubid" => Int4,
);
