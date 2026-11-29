//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select affected object owners from the existing compact private scope summary.

use super::MAX_SLOTS;
use crate::mvcc::native::{NativeRecordIdentity, NativeRecordOwner, NativeSnapshot};
use crate::Result;
use uqa_core::memory::BudgetedVec;

pub(super) fn slots(
    snapshot: &NativeSnapshot,
    owners: &[Option<NativeRecordOwner>; MAX_SLOTS],
) -> Result<[bool; MAX_SLOTS]> {
    let mut affected = [false; MAX_SLOTS];
    let mut after = BudgetedVec::new(snapshot.control.memory());
    loop {
        let page = snapshot.view.private_revision_scopes(
            (!after.is_empty()).then_some(&*after),
            64,
            &snapshot.control,
        )?;
        let Some(last) = page.last() else {
            break;
        };
        after.clear();
        after.extend_from_slice(last.key())?;
        for scope in page.iter() {
            snapshot.control.check()?;
            let owner = NativeRecordIdentity::decode(scope.key())?.owner();
            if !matches!(owner, NativeRecordOwner::Object { .. }) {
                continue;
            }
            for (index, selected) in owners.iter().enumerate() {
                affected[index] |= selected.as_ref() == Some(&owner);
            }
        }
    }
    Ok(affected)
}
