//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` large object calls with transaction-local descriptor or database effects.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LargeObjectFunction {
    Create,
    CreateAutomatic,
    FromBytes,
    Get,
    Put,
    Unlink,
    Open,
    Close,
    Read,
    Write,
    Seek,
    Seek64,
    Tell,
    Tell64,
    Truncate,
    Truncate64,
}

impl LargeObjectFunction {
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "lo_create" => Self::Create,
            "lo_creat" => Self::CreateAutomatic,
            "lo_from_bytea" => Self::FromBytes,
            "lo_get" => Self::Get,
            "lo_put" => Self::Put,
            "lo_unlink" => Self::Unlink,
            "lo_open" => Self::Open,
            "lo_close" => Self::Close,
            "loread" => Self::Read,
            "lowrite" => Self::Write,
            "lo_lseek" => Self::Seek,
            "lo_lseek64" => Self::Seek64,
            "lo_tell" => Self::Tell,
            "lo_tell64" => Self::Tell64,
            "lo_truncate" => Self::Truncate,
            "lo_truncate64" => Self::Truncate64,
            _ => return None,
        })
    }

    pub const fn touches_session_or_database(self) -> bool {
        !matches!(self, Self::Get)
    }

    /// `PostgreSQL` checks write intent when the strict call actually executes, including the mode argument of `lo_open`.
    pub fn read_only_command(self, mode: Option<i32>) -> Option<&'static str> {
        match self {
            Self::Create => Some("lo_create()"),
            Self::CreateAutomatic => Some("lo_creat()"),
            Self::FromBytes => Some("lo_from_bytea()"),
            Self::Put => Some("lo_put()"),
            Self::Unlink => Some("lo_unlink()"),
            Self::Open if mode.is_some_and(|mode| mode & INV_WRITE != 0) => {
                Some("lo_open(INV_WRITE)")
            }
            Self::Write => Some("lowrite()"),
            Self::Truncate => Some("lo_truncate()"),
            Self::Truncate64 => Some("lo_truncate64()"),
            _ => None,
        }
    }
}

pub const INV_WRITE: i32 = 0x0002_0000;
pub const INV_READ: i32 = 0x0004_0000;
