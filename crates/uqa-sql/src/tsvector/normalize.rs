//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply the active configuration's parser and token mappings to document
//! text or to individual operands of a text search query.

use super::{error, lexer, Lexeme, LAST_POSITION, WORD_LIMIT};
use crate::catalog::text_search::{
    definitions::TextSearchDefinitions, DEFAULT_PARSER_OID, SIMPLE_TEMPLATE_OID,
};
use crate::{SQLError, SQLNotice};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

type Result<T> = std::result::Result<T, SQLError>;

/// Look up a configuration only when a document or a query operand is read.
/// Empty queries report a notice without looking up a configuration.
pub struct Normalizer<'a> {
    definitions: &'a TextSearchDefinitions,
    id: u32,
    notice: &'a mut dyn FnMut(SQLNotice),
}

impl<'a> Normalizer<'a> {
    pub fn new(
        definitions: &'a TextSearchDefinitions,
        id: u32,
        notice: &'a mut dyn FnMut(SQLNotice),
    ) -> Self {
        Self {
            definitions,
            id,
            notice,
        }
    }

    pub fn vector(
        &mut self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        let mut entries = ProductionVec::new(*control);
        self.lexemes(text, control, |position, term| {
            let (text, word_memory) = term.into_parts();
            let mut positions = ProductionVec::new(*control);
            positions.push_copy((position, 0))?;
            let (positions, position_memory) = positions.finish()?.into_parts();
            entries.push_produced(control.finish(
                Lexeme { text, positions },
                control.combine(word_memory, position_memory),
            )?)?;
            Ok(())
        })?;
        super::render(
            &super::sort_entries(entries, super::VectorInput::Document, control)?,
            control,
        )
    }

    pub fn query(
        &mut self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        super::query::normalized(text, control, self)
    }

    pub(super) fn empty(&mut self, text: &str, has_operands: bool) {
        let notice = if has_operands {
            SQLNotice::notice(
                "text-search query contains only stop words or doesn't contain lexemes, ignored",
            )
        } else {
            super::query::empty_query(text)
        };
        (self.notice)(notice);
    }

    pub(super) fn lexemes(
        &mut self,
        text: &str,
        control: &ProductionControl<'_>,
        mut visit: impl FnMut(u16, Produced<String>) -> Result<()>,
    ) -> Result<()> {
        control.check()?;
        let config = self.definitions.configuration(self.id).ok_or_else(|| {
            error(
                "XX000",
                format!(
                    "cache lookup failed for text search configuration {}",
                    self.id
                ),
            )
        })?;
        if config.parser != DEFAULT_PARSER_OID {
            return Err(error(
                "XX000",
                format!(
                    "cache lookup failed for text search parser {}",
                    config.parser
                ),
            ));
        }
        let mut position = 0;
        lexer::tokens(text, control, |kind, word| {
            if word.len() >= WORD_LIMIT {
                (self.notice)(
                    SQLNotice::notice("word is too long to be indexed")
                        .with_sqlstate("54000")
                        .with_detail(format!(
                            "Words longer than {WORD_LIMIT} characters are ignored."
                        )),
                );
                return Ok(());
            }
            // Both installed templates recognize every input in a mapped
            // token class. The first such dictionary consumes the token.
            let Some(id) = config.dictionaries(kind as i32).next() else {
                return Ok(());
            };
            let dictionary = self.definitions.dictionary(id).ok_or_else(|| {
                error(
                    "XX000",
                    format!("cache lookup failed for text search dictionary {id}"),
                )
            })?;
            let term = crate::expr::search_lowercase(word, control)?;
            position = (position + 1).min(LAST_POSITION);
            if dictionary.template_oid != SIMPLE_TEMPLATE_OID {
                return Err(SQLError::Unsupported(format!(
                    "text search dictionary {}",
                    dictionary.name
                )));
            }
            visit(position, term)
        })
    }
}
