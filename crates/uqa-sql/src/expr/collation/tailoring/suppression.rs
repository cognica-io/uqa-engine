//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply a suppression at its position in the ICU rule stream. Later relations can
//! reintroduce a context for the same character.

use super::{emit_base, Builder, Element, ProductionVec, SQLError};
use crate::catalog::collations::RuleSet;
use crate::expr::collation::elements::CollationElement32;

impl Builder<'_, '_> {
    pub(super) fn suppress(&mut self, set: &RuleSet) -> Result<(), SQLError> {
        let mut affected = ProductionVec::new(self.control);
        for (&ch, _) in &self.heads {
            if set.contains(u32::from(ch), &self.control)? {
                affected.push_copy(ch)?;
            }
        }
        for &ch in affected.iter() {
            self.suppress_head(ch)?;
        }
        let root = self.root_tables.root;
        let locale = self.locale_tables.tailoring;
        for tables in std::iter::once(root).chain((!std::ptr::eq(root, locale)).then_some(locale)) {
            for range in tables.trie.iter_ranges() {
                self.control.check()?;
                if CollationElement32::new(range.value).has_context() {
                    for ch in range.range.filter_map(char::from_u32) {
                        if self.heads.get(&ch).is_none()
                            && set.contains(u32::from(ch), &self.control)?
                        {
                            self.suppress_head(ch)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn suppress_head(&mut self, ch: char) -> Result<(), SQLError> {
        let mut values = ProductionVec::new(self.control);
        let mut entry = self.heads.get(&ch).copied();
        loop {
            self.control.check()?;
            let Some(index) = entry else {
                emit_base(&[ch], &[], self.root_tables, &self.control, |ce| {
                    Ok(values.push_copy(Element::from_base(ce))?)
                })?;
                break;
            };
            let mapping = &self.mappings[index];
            if mapping.prefix.is_empty() && mapping.text.len() == 1 {
                if mapping.previous.is_none() {
                    self.heads.insert_copy(ch, index)?;
                    return Ok(());
                }
                values.extend_from_slice(&mapping.values)?;
                break;
            }
            entry = mapping.previous;
        }
        let mut text = ProductionVec::new(self.control);
        text.push_copy(ch)?;
        self.add_mapping(
            ProductionVec::new(self.control).finish()?,
            text.finish()?,
            values.finish()?,
            None,
        )
    }
}
