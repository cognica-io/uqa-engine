//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Signatures and catalog identities of `PostgreSQL` privilege inquiries backed by object ACLs.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum ObjectPrivilegeFunction {
    LargeObject,
    Parameter,
}

#[derive(Debug, Clone, Copy)]
pub struct InquiryOverload {
    pub oid: i64,
    pub source: &'static str,
    pub argument_oids: &'static [i64],
}

impl ObjectPrivilegeFunction {
    pub const fn name(self) -> &'static str {
        match self {
            Self::LargeObject => "has_largeobject_privilege",
            Self::Parameter => "has_parameter_privilege",
        }
    }

    /// Resolve an unbound built-in name after namespace normalization.
    pub fn named(name: &str) -> Option<Self> {
        [Self::LargeObject, Self::Parameter]
            .into_iter()
            .find(|function| function.name() == name)
    }

    pub(crate) const fn has_overload(self, oid: i64) -> bool {
        let mut overloads = self.overloads();
        while let [overload, rest @ ..] = overloads {
            if overload.oid == oid {
                return true;
            }
            overloads = rest;
        }
        false
    }

    pub const fn overloads(self) -> &'static [InquiryOverload] {
        match self {
            Self::LargeObject => &[
                InquiryOverload {
                    oid: 6348,
                    source: "has_largeobject_privilege_name_id",
                    argument_oids: &[19, 26, 25],
                },
                InquiryOverload {
                    oid: 6349,
                    source: "has_largeobject_privilege_id",
                    argument_oids: &[26, 25],
                },
                InquiryOverload {
                    oid: 6350,
                    source: "has_largeobject_privilege_id_id",
                    argument_oids: &[26, 26, 25],
                },
            ],
            Self::Parameter => &[
                InquiryOverload {
                    oid: 6205,
                    source: "has_parameter_privilege_name_name",
                    argument_oids: &[19, 25, 25],
                },
                InquiryOverload {
                    oid: 6206,
                    source: "has_parameter_privilege_id_name",
                    argument_oids: &[26, 25, 25],
                },
                InquiryOverload {
                    oid: 6207,
                    source: "has_parameter_privilege_name",
                    argument_oids: &[25, 25],
                },
            ],
        }
    }
}
