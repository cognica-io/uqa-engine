//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A single borrowed fixed-signature registry serves binding validation and ordinary candidate construction.

use crate::ast::{ColumnType, ExpressionPseudoType, FunctionDispatch};
use crate::ScalarExpr;

#[derive(Clone, Copy)]
pub(crate) enum ArgumentObservation {
    Type,
    Collation,
}

impl ArgumentObservation {
    pub(crate) fn selected(dispatch: Option<FunctionDispatch>) -> Option<Self> {
        match dispatch? {
            FunctionDispatch::TypeOf { .. } => Some(Self::Type),
            FunctionDispatch::CollationFor { .. } => Some(Self::Collation),
            _ => None,
        }
    }

    fn type_of(ty: Option<&ColumnType>) -> FunctionDispatch {
        FunctionDispatch::TypeOf {
            type_oid: ty.map_or(ExpressionPseudoType::Unknown as u32, Self::type_oid),
        }
    }

    fn type_oid(ty: &ColumnType) -> u32 {
        u32::try_from(crate::catalog::type_metadata::pg_type_oid(ty))
            .expect("catalog type identity")
    }

    pub(crate) fn bind(self, ty: Option<&ColumnType>, collation_oid: u32) -> FunctionDispatch {
        match self {
            Self::Type => Self::type_of(ty),
            Self::Collation => FunctionDispatch::CollationFor {
                collation_oid,
                noncollatable_type_oid: ty
                    .filter(|ty| crate::catalog::type_metadata::pg_type_collation_oid(ty) == 0)
                    .map(Self::type_oid),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum Implementation {
    Routine,
    Fixed(FunctionDispatch),
    Observer(ArgumentObservation),
}

mod catalog;
mod index;
mod privileges;
mod type_support;
pub(super) use index::Overloads;

pub(super) struct Signature {
    pub(super) oid: Option<std::num::NonZeroU32>,
    pub(super) argument_types: &'static [ColumnType],
    pub(super) argument_names: &'static [&'static str],
    pub(super) defaults: &'static [ScalarExpr],
    implementation: Implementation,
    pub(super) return_type: ColumnType,
}

impl Signature {
    pub(super) const fn new(
        argument_types: &'static [ColumnType],
        return_type: ColumnType,
    ) -> Self {
        Self::defaulted(argument_types, &[], &[], return_type)
    }

    pub(super) const fn named(
        argument_types: &'static [ColumnType],
        argument_names: &'static [&'static str],
        return_type: ColumnType,
    ) -> Self {
        Self::defaulted(argument_types, argument_names, &[], return_type)
    }

    pub(super) const fn defaulted(
        argument_types: &'static [ColumnType],
        argument_names: &'static [&'static str],
        defaults: &'static [ScalarExpr],
        return_type: ColumnType,
    ) -> Self {
        Self {
            argument_types,
            argument_names,
            defaults,
            oid: None,
            implementation: Implementation::Routine,
            return_type,
        }
    }

    fn observing(observation: ArgumentObservation, return_type: ColumnType) -> Self {
        Self {
            implementation: Implementation::Observer(observation),
            ..Self::new(
                const { &[ColumnType::Pseudo(ExpressionPseudoType::Any)] },
                return_type,
            )
        }
    }

    pub(super) const fn with_dispatch(mut self, dispatch: FunctionDispatch) -> Self {
        self.implementation = Implementation::Fixed(dispatch);
        self
    }

    pub(super) fn with_catalog_oid(mut self, oid: std::num::NonZeroU32) -> Self {
        self.oid = Some(oid);
        self
    }

    pub(super) fn selected_oid(
        &self,
        name: &str,
        types: &[String],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<std::num::NonZeroU32>, crate::SQLError> {
        match self.oid {
            Some(oid) => Ok(Some(oid)),
            None => crate::catalog::builtin_routines::declaration_oid(name, types, control),
        }
    }

    pub(super) fn default_argument(&self, position: usize) -> Option<&'static ScalarExpr> {
        let first = self.argument_types.len() - self.defaults.len();
        self.defaults.get(position.checked_sub(first)?)
    }

    pub(super) fn observer(&self) -> Option<ArgumentObservation> {
        match self.implementation {
            Implementation::Observer(observer) => Some(observer),
            _ => None,
        }
    }

    pub(super) fn fixed_dispatch(&self) -> Option<FunctionDispatch> {
        match self.implementation {
            Implementation::Fixed(dispatch) => Some(dispatch),
            _ => None,
        }
    }

    pub(super) fn bind_dispatch(
        &self,
        retained: Option<FunctionDispatch>,
        arguments: &[ScalarExpr],
        argument_types: &[Option<ColumnType>],
    ) -> Option<FunctionDispatch> {
        match (self.implementation, retained) {
            (
                Implementation::Observer(ArgumentObservation::Type),
                Some(dispatch @ FunctionDispatch::TypeOf { .. }),
            )
            | (
                Implementation::Observer(ArgumentObservation::Collation),
                Some(dispatch @ FunctionDispatch::CollationFor { .. }),
            ) => Some(dispatch),
            (Implementation::Observer(ArgumentObservation::Type), _) => {
                let ([argument], [ty]) = (arguments, argument_types) else {
                    return None;
                };
                let ty = ty.as_ref().filter(|_| {
                    !super::super::is_unknown_literal(super::named_argument_value(argument))
                });
                Some(ArgumentObservation::type_of(ty))
            }
            _ => self.fixed_dispatch(),
        }
    }
}

pub(super) struct Declaration {
    pub(super) names: &'static [&'static str],
    pub(super) overloads: fn() -> Overloads,
}

macro_rules! overloads {
    ($signatures:expr, $count:expr) => {{
        static ORDER: std::sync::OnceLock<[usize; $count]> = std::sync::OnceLock::new();
        $crate::type_resolution::fixed_builtin::registry::Overloads::new($signatures, &ORDER)
    }};
}
pub(super) use overloads;

macro_rules! declarations {
    ($visibility:vis static $table:ident; $($($name:literal)|+ => $signatures:expr),* $(,)?) => {
        $visibility static $table: &[$crate::type_resolution::fixed_builtin::registry::Declaration] = &[
            $($crate::type_resolution::fixed_builtin::registry::Declaration {
                names: &[$($name),+],
                overloads: || {
                    // Both declaration traversal and indexed lookup borrow this one set of overloads.
                    static SIGNATURES: &[Signature] = $signatures;
                    $crate::type_resolution::fixed_builtin::registry::overloads!(SIGNATURES, SIGNATURES.len())
                },
            },)*
        ];
    };
}
pub(super) use declarations;

pub(super) fn registered_name(name: &str) -> Option<&'static str> {
    index::lookup(name).map(|(name, _)| name)
}

pub(super) fn lookup(name: &str) -> Option<(&'static str, &'static [Signature])> {
    let (name, entry) = index::lookup(name)?;
    Some((name, (entry.overloads)().signatures))
}

static DYNAMIC_SIGNATURES: &[Declaration] = &[
    Declaration {
        names: &[crate::catalog::builtin_routines::POINT.name],
        overloads: || {
            static SIGNATURES: std::sync::LazyLock<[Signature; 1]> =
                std::sync::LazyLock::new(|| {
                    [Signature::new(
                        const { &[ColumnType::DoublePrecision, ColumnType::DoublePrecision] },
                        ColumnType::Point,
                    )
                    .with_catalog_oid(
                        crate::catalog::builtin_routines::POINT
                            .identity()
                            .nonzero_oid(),
                    )]
                });
            overloads!(&*SIGNATURES, 1)
        },
    },
    Declaration {
        names: &["pg_collation_for"],
        overloads: || {
            static SIGNATURES: std::sync::LazyLock<[Signature; 1]> =
                std::sync::LazyLock::new(|| {
                    [Signature::observing(
                        ArgumentObservation::Collation,
                        ColumnType::Text,
                    )]
                });
            overloads!(&*SIGNATURES, 1)
        },
    },
    Declaration {
        names: &["pg_typeof"],
        overloads: || {
            static SIGNATURES: std::sync::LazyLock<[Signature; 1]> =
                std::sync::LazyLock::new(|| {
                    [Signature::observing(
                        ArgumentObservation::Type,
                        ColumnType::Regtype,
                    )]
                });
            overloads!(&*SIGNATURES, 1)
        },
    },
];

declarations! { static LOCAL;
        "abs" => &[
            Signature::new(const { &[ColumnType::SmallInteger] }, ColumnType::SmallInteger),
            Signature::new(const { &[ColumnType::Integer] }, ColumnType::Integer),
            Signature::new(const { &[ColumnType::BigInteger] }, ColumnType::BigInteger),
            Signature::new(const { &[ColumnType::Real] }, ColumnType::Real),
            Signature::new(const { &[ColumnType::DoublePrecision] }, ColumnType::DoublePrecision),
            Signature::new(&NUMERIC_UNARY_ARGUMENTS, numeric_type()),
        ],
        "reverse" => &[
            Signature::new(const { &[ColumnType::Text] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Bytea] }, ColumnType::Bytea),
        ],
        "repeat" => &[Signature::new(const { &[ColumnType::Text, ColumnType::Integer] }, ColumnType::Text)],
        "get_byte" => &[Signature::new(const { &[ColumnType::Bytea, ColumnType::Integer] }, ColumnType::Integer)],
        "lo_create" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Oid)],
        "lo_creat" => &[Signature::new(const { &[ColumnType::Integer] }, ColumnType::Oid)],
        "lo_from_bytea" => &[Signature::new(const { &[ColumnType::Oid, ColumnType::Bytea] }, ColumnType::Oid)],
        "lo_get" => &[
            Signature::new(const { &[ColumnType::Oid] }, ColumnType::Bytea),
            Signature::new(const { &[ColumnType::Oid, ColumnType::BigInteger, ColumnType::Integer] }, ColumnType::Bytea),
        ],
        "lo_put" => &[Signature::new(const { &[ColumnType::Oid, ColumnType::BigInteger, ColumnType::Bytea] }, ColumnType::Void)],
        "lo_unlink" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Integer)],
        "lo_open" => &[Signature::new(const { &[ColumnType::Oid, ColumnType::Integer] }, ColumnType::Integer)],
        "lo_close" | "lo_tell" => &[Signature::new(const { &[ColumnType::Integer] }, ColumnType::Integer)],
        "lo_tell64" => &[Signature::new(const { &[ColumnType::Integer] }, ColumnType::BigInteger)],
        "loread" => &[Signature::new(const { &[ColumnType::Integer, ColumnType::Integer] }, ColumnType::Bytea)],
        "lowrite" => &[Signature::new(const { &[ColumnType::Integer, ColumnType::Bytea] }, ColumnType::Integer)],
        "lo_lseek" => &[Signature::new(const { &[ColumnType::Integer, ColumnType::Integer, ColumnType::Integer] }, ColumnType::Integer)],
        "lo_lseek64" => &[Signature::new(const { &[ColumnType::Integer, ColumnType::BigInteger, ColumnType::Integer] }, ColumnType::BigInteger)],
        "lo_truncate" => &[Signature::new(const { &[ColumnType::Integer, ColumnType::Integer] }, ColumnType::Integer)],
        "lo_truncate64" => &[Signature::new(const { &[ColumnType::Integer, ColumnType::BigInteger] }, ColumnType::Integer)],
        "nextval" | "currval" => &[Signature::new(const { &[ColumnType::Regclass] }, ColumnType::BigInteger)],
        "setval" => &[
            Signature::new(const { &[ColumnType::Regclass, ColumnType::BigInteger] }, ColumnType::BigInteger),
            Signature::new(const { &[ColumnType::Regclass, ColumnType::BigInteger, ColumnType::Boolean] }, ColumnType::BigInteger),
        ],
        "hashtext" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Integer)],
        "hashtextextended" => &[Signature::new(const { &[ColumnType::Text, ColumnType::BigInteger] }, ColumnType::BigInteger)],
        "hashbpchar" => &[Signature::new(const { &[ColumnType::Bpchar] }, ColumnType::Integer)],
        "hashbpcharextended" => &[Signature::new(const { &[ColumnType::Bpchar, ColumnType::BigInteger] }, ColumnType::BigInteger)],
        "md5" => &[
            Signature::new(const { &[ColumnType::Text] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Bytea] }, ColumnType::Text),
        ],
        "length" | "octet_length" => &[
            Signature::new(const { &[ColumnType::Text] }, ColumnType::Integer),
            Signature::new(const { &[ColumnType::Bpchar] }, ColumnType::Integer),
            Signature::new(const { &[ColumnType::Bytea] }, ColumnType::Integer),
        ],
        "char_length" | "character_length" => &[
            Signature::new(const { &[ColumnType::Text] }, ColumnType::Integer),
            Signature::new(const { &[ColumnType::Bpchar] }, ColumnType::Integer),
        ],
        "bit_length" => &[
            Signature::new(const { &[ColumnType::Text] }, ColumnType::Integer),
            Signature::new(const { &[ColumnType::Bytea] }, ColumnType::Integer),
        ],
        "gamma" | "lgamma" => &[Signature::new(const { &[ColumnType::DoublePrecision] },
            ColumnType::DoublePrecision,
        )],
        "json_strip_nulls" => &[Signature::defaulted(const { &[ColumnType::Json, ColumnType::Boolean] },
            &["target", "strip_in_arrays"],
            const { &[ScalarExpr::Literal(uqa_core::Value::Bool(false))] },
            ColumnType::Json,
        )],
        "jsonb_strip_nulls" => &[Signature::defaulted(const { &[ColumnType::JsonB, ColumnType::Boolean] },
            &["target", "strip_in_arrays"],
            const { &[ScalarExpr::Literal(uqa_core::Value::Bool(false))] },
            ColumnType::JsonB,
        )],
        "to_bin" => &[
            Signature::new(const { &[ColumnType::Integer] }, ColumnType::Text).with_dispatch(FunctionDispatch::ToBinInt4),
            Signature::new(const { &[ColumnType::BigInteger] }, ColumnType::Text).with_dispatch(FunctionDispatch::ToBinInt8),
        ],
        "to_hex" => &[
            Signature::new(const { &[ColumnType::Integer] }, ColumnType::Text).with_dispatch(FunctionDispatch::ToHexInt4),
            Signature::new(const { &[ColumnType::BigInteger] }, ColumnType::Text).with_dispatch(FunctionDispatch::ToHexInt8),
        ],
        "to_oct" => &[
            Signature::new(const { &[ColumnType::Integer] }, ColumnType::Text).with_dispatch(FunctionDispatch::ToOctInt4),
            Signature::new(const { &[ColumnType::BigInteger] }, ColumnType::Text).with_dispatch(FunctionDispatch::ToOctInt8),
        ],
        "random" => &[
            Signature::new(&[], ColumnType::DoublePrecision),
            Signature::named(const { &[ColumnType::Integer, ColumnType::Integer] },
                &["min", "max"],
                ColumnType::Integer,
            ).with_dispatch(FunctionDispatch::RandomInt4Range),
            Signature::named(const { &[ColumnType::BigInteger, ColumnType::BigInteger] },
                &["min", "max"],
                ColumnType::BigInteger,
            ).with_dispatch(FunctionDispatch::RandomInt8Range),
            Signature::named(&NUMERIC_BINARY_ARGUMENTS,
                &["min", "max"],
                numeric_type(),
            ).with_dispatch(FunctionDispatch::RandomNumericRange),
        ],
        "uuid_extract_timestamp" => &[Signature::new(const { &[ColumnType::Uuid] },
            ColumnType::TimestampTz,
        )],
        "uuid_extract_version" => &[Signature::new(const { &[ColumnType::Uuid] },
            ColumnType::SmallInteger,
        )],
        "make_timestamp" => &[Signature::named(
            const { &[ColumnType::Integer, ColumnType::Integer, ColumnType::Integer, ColumnType::Integer, ColumnType::Integer, ColumnType::DoublePrecision] },
            &["year", "month", "mday", "hour", "min", "sec"], ColumnType::Timestamp,
        )],
        "justify_days" | "justify_hours" | "justify_interval" => &[Signature::new(const { &[ColumnType::Interval] },
            ColumnType::Interval,
        )],
        "gen_random_uuid" | "uuidv4" => &[Signature::new(&[], ColumnType::Uuid)],
        "uuidv7" => &[
            Signature::new(&[], ColumnType::Uuid),
            Signature::named(const { &[ColumnType::Interval] },
                &["shift"],
                ColumnType::Uuid,
            ),
        ],
        "casefold" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Text)],
        "int4range_subdiff" => &[Signature::new(const { &[ColumnType::Integer, ColumnType::Integer] }, ColumnType::DoublePrecision)],
        "int8range_subdiff" => &[Signature::new(const { &[ColumnType::BigInteger, ColumnType::BigInteger] }, ColumnType::DoublePrecision)],
        "numrange_subdiff" => &[Signature::new(&NUMERIC_BINARY_ARGUMENTS, ColumnType::DoublePrecision)],
        "daterange_subdiff" => &[Signature::new(const { &[ColumnType::Date, ColumnType::Date] }, ColumnType::DoublePrecision)],
        "tsrange_subdiff" => &[Signature::new(const { &[ColumnType::Timestamp, ColumnType::Timestamp] }, ColumnType::DoublePrecision)],
        "tstzrange_subdiff" => &[Signature::new(const { &[ColumnType::TimestampTz, ColumnType::TimestampTz] }, ColumnType::DoublePrecision)],
        "pg_operator_is_visible" | "pg_opclass_is_visible" | "pg_opfamily_is_visible" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Boolean)],
        "to_regoper" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Regoper)],
        "to_regoperator" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Regoperator)],
        "to_regproc" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Regproc)],
        "to_regprocedure" => &[Signature::new(const { &[ColumnType::Text] },
            ColumnType::Regprocedure,
        )],
        "to_regclass" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Regclass)],
        "to_regcollation" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Regcollation)],
        "to_regnamespace" => &[Signature::new(const { &[ColumnType::Text] },
            ColumnType::Regnamespace,
        )],
        "to_regrole" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Regrole)],
        "to_regtype" => &[Signature::new(const { &[ColumnType::Text] }, ColumnType::Regtype)],
        "pg_get_expr" => &[
            Signature::new(const { &[ColumnType::PgNodeTree, ColumnType::Oid] },
                ColumnType::Text,
            ),
            Signature::new(const { &[ColumnType::PgNodeTree, ColumnType::Oid, ColumnType::Boolean] },
                ColumnType::Text,
            ),
        ],
        "pg_get_partkeydef" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Text)],
        "pg_get_userbyid" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Name)],
        "pg_char_to_encoding" => &[Signature::new(const { &[ColumnType::Name] }, ColumnType::Integer)],
        "pg_encoding_to_char" => &[Signature::new(const { &[ColumnType::Integer] }, ColumnType::Name)],
        "ts_token_type" => &[
            Signature::named(const { &[ColumnType::Oid] }, &["parser_oid"], ColumnType::Record),
            Signature::named(const { &[ColumnType::Text] }, &["parser_name"], ColumnType::Record),
        ],
        "pg_my_temp_schema" => &[Signature::new(&[], ColumnType::Oid)],
        "pg_is_other_temp_schema" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Boolean)],
        "pg_trigger_depth" => &[Signature::new(&[], ColumnType::Integer)],
        "pg_sleep" => &[Signature::new(const { &[ColumnType::DoublePrecision] }, ColumnType::Void)],
        "pg_sleep_for" => &[Signature::new(const { &[ColumnType::Interval] }, ColumnType::Void)],
        "pg_sleep_until" => &[Signature::new(const { &[ColumnType::TimestampTz] }, ColumnType::Void)],
        "set_config" => &[Signature::new(
            const { &[ColumnType::Text, ColumnType::Text, ColumnType::Boolean] },
            ColumnType::Text,
        )],
        "current_setting" => &[
            Signature::new(const { &[ColumnType::Text] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Text, ColumnType::Boolean] },
                ColumnType::Text,
            ),
        ],
        "version" | "pg_listening_channels" => &[Signature::new(&[], ColumnType::Text)],
        "pg_notify" => &[Signature::new(const { &[ColumnType::Text, ColumnType::Text] },
            ColumnType::Void,
        )],
        "pg_notification_queue_usage" => {
            &[Signature::new(&[], ColumnType::DoublePrecision)]
        },
        "pg_extension_config_dump" => &[Signature::new(const { &[ColumnType::Regclass, ColumnType::Text] },ColumnType::Void)],
        "pg_get_serial_sequence" => &[Signature::new(const { &[ColumnType::Text, ColumnType::Text] },
            ColumnType::Text,
        )],
        "pg_collation_actual_version" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Text)],
        "pg_get_sequence_data" => &[Signature::new(const { &[ColumnType::Regclass] },
            ColumnType::Record,
        )],
        "pg_sequence_last_value" => &[Signature::new(const { &[ColumnType::Regclass] },
            ColumnType::BigInteger,
        )],
        "pg_sequence_parameters" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Record)],
        "pg_get_triggerdef" | "pg_get_ruledef" => &[
            Signature::new(const { &[ColumnType::Oid] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Boolean] },
                ColumnType::Text,
            ),
        ],
        "obj_description" => &[
            Signature::new(const { &[ColumnType::Oid] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Name] }, ColumnType::Text),
        ],
        "shobj_description" => &[Signature::new(const { &[ColumnType::Oid, ColumnType::Name] }, ColumnType::Text)],
        "pg_describe_object" => &[Signature::new(const { &[ColumnType::Oid, ColumnType::Oid, ColumnType::Integer] },
            ColumnType::Text,
        )],
        "format_type" => &[Signature::new(const { &[ColumnType::Oid, ColumnType::Integer] },
            ColumnType::Text,
        )],
        "pg_get_constraintdef" => &[
            Signature::new(const { &[ColumnType::Oid] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Boolean] },
                ColumnType::Text,
            ),
        ],
        "pg_get_function_arguments"
        | "pg_get_function_identity_arguments"
        | "pg_get_function_result"
        | "pg_get_functiondef"
            | "pg_get_function_sqlbody" => &[Signature::new(const { &[ColumnType::Oid] }, ColumnType::Text)],
        "pg_get_indexdef" => &[
            Signature::new(const { &[ColumnType::Oid] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Integer, ColumnType::Boolean] },
                ColumnType::Text,
            ),
        ],
        "pg_get_viewdef" => &[
            Signature::new(const { &[ColumnType::Text] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Oid] }, ColumnType::Text),
            Signature::new(const { &[ColumnType::Text, ColumnType::Boolean] },
                ColumnType::Text,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Boolean] },
                ColumnType::Text,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Integer] },
                ColumnType::Text,
            ),
        ],
        "pg_has_role" => &[
            Signature::new(const { &[ColumnType::Name, ColumnType::Name, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Name, ColumnType::Oid, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Name, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Oid, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Name, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Text] },
                ColumnType::Boolean,
            ),
        ],
        "has_column_privilege" => &[
            Signature::new(const { &[
                    ColumnType::Name,
                    ColumnType::Text,
                    ColumnType::Text,
                    ColumnType::Text,
                ] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[
                    ColumnType::Name,
                    ColumnType::Text,
                    ColumnType::SmallInteger,
                    ColumnType::Text,
                ] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[
                    ColumnType::Name,
                    ColumnType::Oid,
                    ColumnType::Text,
                    ColumnType::Text,
                ] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[
                    ColumnType::Name,
                    ColumnType::Oid,
                    ColumnType::SmallInteger,
                    ColumnType::Text,
                ] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[
                    ColumnType::Oid,
                    ColumnType::Text,
                    ColumnType::Text,
                    ColumnType::Text,
                ] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[
                    ColumnType::Oid,
                    ColumnType::Text,
                    ColumnType::SmallInteger,
                    ColumnType::Text,
                ] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[
                    ColumnType::Oid,
                    ColumnType::Oid,
                    ColumnType::Text,
                    ColumnType::Text,
                ] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[
                    ColumnType::Oid,
                    ColumnType::Oid,
                    ColumnType::SmallInteger,
                    ColumnType::Text,
                ] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Text, ColumnType::Text, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Text, ColumnType::SmallInteger, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Text, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::SmallInteger, ColumnType::Text] },
                ColumnType::Boolean,
            ),
        ],
        "has_table_privilege"
        | "has_any_column_privilege"
        | "has_database_privilege"
        | "has_schema_privilege"
        | "has_sequence_privilege"
        | "has_function_privilege"
        | "has_type_privilege" => &[
            Signature::new(const { &[ColumnType::Name, ColumnType::Text, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Name, ColumnType::Oid, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Text, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Oid, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Text, ColumnType::Text] },
                ColumnType::Boolean,
            ),
            Signature::new(const { &[ColumnType::Oid, ColumnType::Text] },
                ColumnType::Boolean,
            ),
        ],

}

pub(super) static NUMERIC_UNARY_ARGUMENTS: [ColumnType; 1] = [numeric_type()];
pub(super) static NUMERIC_BINARY_ARGUMENTS: [ColumnType; 2] = [numeric_type(), numeric_type()];
pub(super) static NUMERIC_TERNARY_ARGUMENTS: [ColumnType; 3] =
    [numeric_type(), numeric_type(), numeric_type()];
pub(super) static NUMERIC_SCALE_ARGUMENTS: [ColumnType; 2] = [numeric_type(), ColumnType::Integer];

pub(super) const fn numeric_type() -> ColumnType {
    ColumnType::Numeric {
        precision: None,
        scale: None,
    }
}

impl super::super::overload_resolution::SignatureParameters for Signature {
    fn accepts_polymorphic_types(&self) -> bool {
        true
    }
    fn parameter_count(&self) -> usize {
        self.argument_types.len()
    }
    fn name(&self, index: usize) -> Option<&str> {
        self.argument_names.get(index).copied()
    }
    fn has_default(&self, index: usize) -> bool {
        self.default_argument(index).is_some()
    }
    fn builtin_canonical_type(&self, index: usize) -> Option<&'static str> {
        super::super::overload_resolution::builtin_canonical_type_name(&self.argument_types[index])
    }
    fn canonical_type(
        &self,
        index: usize,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<String>, uqa_core::ValueRetentionError> {
        super::super::overload_resolution::canonical_column_type_name_with_control(
            &self.argument_types[index],
            control,
        )
    }
}

/// A stored fixed binding selects one immutable descriptor without constructing candidate payloads.
pub(super) fn bound_signature(
    binding: &crate::ast::FunctionBinding,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<&'static Signature>, crate::SQLError> {
    control.check()?;
    if !binding.builtin {
        return Ok(None);
    }
    let Some((namespace, _)) = binding.name.split_once('.') else {
        return Ok(None);
    };
    if !namespace.eq_ignore_ascii_case("pg_catalog") {
        return Ok(None);
    }
    let Some((_, entry)) = index::lookup(&binding.name) else {
        return Ok(None);
    };
    (entry.overloads)().bound_signature(binding, control)
}

#[cfg(test)]
mod tests;
