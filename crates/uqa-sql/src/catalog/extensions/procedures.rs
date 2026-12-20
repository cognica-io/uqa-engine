//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reserved model procedures. Both kinds of lowering resolve a canonical
//! procedure reference here, before overload resolution for ordinary routines.

use crate::{ast::ColumnType, ir::ScalarCallArgument, SQLError};
use uqa_core::{RelationIdentity, RelationName};

pub const MODEL_SCHEMA: &str = "uqa_data_model";

pub(super) fn local_name(name: &str) -> Option<RelationName<'_>> {
    let reference = RelationIdentity::borrowed_reference(name)?;
    (reference.schema? == RelationName::decoded(MODEL_SCHEMA)).then_some(reference.name)
}

macro_rules! procedures {
    ($($variant:ident => $name:literal ($($parameter:ident),*)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum ModelProcedure { $($variant),+ }

        impl ModelProcedure {
            pub(crate) fn resolve(name: &str) -> Option<Self> {
                let local=local_name(name)?;
                $(if local == RelationName::decoded($name) {
                    return Some(Self::$variant);
                })+
                None
            }

            fn signature(self) -> (&'static str, &'static [ColumnType]) {
                match self {
                    $(Self::$variant => {
                        const PARAMETERS: &[ColumnType] = &[$(ColumnType::$parameter),*];
                        ($name, PARAMETERS)
                    }),+
                }
            }
        }
    };
}

procedures! {
    Create => "create_instance"(Text, Text, JSONB),
    Apply => "apply"(Text, Text, JSONB),
    Analyze => "analyze_instance"(Text),
    Upgrade => "upgrade_instance"(Text, BigInteger, JSONB),
    Rename => "rename_instance"(Text, Text),
    SetSchema => "set_schema"(Text, Text),
    SetOwner => "set_owner"(Text, Text),
    Grant => "grant_operation"(Text, Text, Text),
    Revoke => "revoke_operation"(Text, Text, Text),
    Drop => "drop_instance"(Text, Boolean),
}

pub(super) fn accepts_type(source: &ColumnType, target: &ColumnType) -> bool {
    let source = crate::type_resolution::base_type(source);
    crate::catalog::type_metadata::pg_type_oid(source)
        == crate::catalog::type_metadata::pg_type_oid(target)
        || crate::type_resolution::cast_catalog_entry(source, target)
            .is_some_and(|cast| cast.context == b'i')
}

impl ModelProcedure {
    /// All model procedures accept positional SQL arguments. Only the final
    /// CASCADE flag on drop has a default (RESTRICT).
    pub fn parameters(
        self,
        arguments: &[ScalarCallArgument<'_>],
        types: &[Option<ColumnType>],
    ) -> Result<&'static [ColumnType], SQLError> {
        let (name, targets) = self.signature();
        let default_drop = self == Self::Drop && arguments.len() + 1 == targets.len();
        if (!default_drop && arguments.len() != targets.len())
            || arguments.len() != types.len()
            || types
                .iter()
                .zip(targets)
                .any(|(source, target)| source.as_ref().is_some_and(|ty| !accepts_type(ty, target)))
            || arguments
                .iter()
                .any(|argument| argument.name.is_some() || argument.explicit_variadic)
        {
            return Err(SQLError::Routine {
                sqlstate: "42883".into(),
                message: format!("invalid arguments for procedure {MODEL_SCHEMA}.{name}"),
            });
        }
        Ok(&targets[..arguments.len()])
    }
}
