//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text search objects reference their namespace, parser, dictionary chain and template.

use super::{CatalogObjects, DependencyBuilder, References};
use crate::catalog::{
    context::CatalogContext, projection::regtypes::input::namespaced::first_visible_oid,
    CatalogReadView,
};
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    ast::TextSearchObjectKind,
    catalog::{
        dependencies::{
            DependencyKind, ObjectAddress, TEXT_SEARCH_CONFIG_CLASS, TEXT_SEARCH_DICTIONARY_CLASS,
            TEXT_SEARCH_PARSER_CLASS, TEXT_SEARCH_TEMPLATE_CLASS,
        },
        text_search::{
            DEFAULT_PARSER, SIMPLE_CONFIGURATION_OID, SIMPLE_DICTIONARY_OID, SNOWBALL_TEMPLATE_OID,
            TEMPLATES,
        },
    },
    SQLError,
};

impl CatalogObjects {
    pub(super) fn collect_text_search(&mut self, catalog: &CatalogReadView) {
        let definitions = &catalog.snapshot().definitions.text_search_definitions;
        for cfg in definitions.configurations() {
            self.text_search_configuration_names
                .entry(cfg.schema.to_owned())
                .or_default()
                .insert(cfg.name.to_owned(), cfg.oid);
            if cfg.oid != SIMPLE_CONFIGURATION_OID {
                self.unpin(ObjectAddress::whole(TEXT_SEARCH_CONFIG_CLASS, cfg.oid));
            }
        }
        self.text_search_definitions = definitions.as_ref().clone();
        // Committed mappings may still reference a concurrently removed dictionary at its original OID.
        for dict in uqa_sql::catalog::text_search::CONFIGURATIONS
            .iter()
            .map(|cfg| &cfg.dictionary)
            .filter(|dict| dict.oid != SIMPLE_DICTIONARY_OID)
        {
            self.unpin(ObjectAddress::whole(TEXT_SEARCH_DICTIONARY_CLASS, dict.oid));
        }
        self.unpin(ObjectAddress::whole(
            TEXT_SEARCH_TEMPLATE_CLASS,
            SNOWBALL_TEMPLATE_OID,
        ));
    }
}

impl DependencyBuilder<'_> {
    pub(super) fn record_text_search(&mut self) {
        for cfg in self
            .catalog
            .snapshot()
            .definitions
            .text_search_definitions
            .configurations()
        {
            let address = ObjectAddress::whole(TEXT_SEARCH_CONFIG_CLASS, cfg.oid);
            self.record_namespace(address, cfg.schema);
            let mut references = References::default();
            references.add(ObjectAddress::whole(TEXT_SEARCH_PARSER_CLASS, cfg.parser));
            for (_, _, dict) in cfg.mappings() {
                references.add(ObjectAddress::whole(TEXT_SEARCH_DICTIONARY_CLASS, dict));
            }
            self.recorder
                .record_references(address, references, DependencyKind::Normal);
        }
        for dict in self
            .catalog
            .snapshot()
            .definitions
            .text_search_definitions
            .dictionaries()
        {
            self.recorder.record(
                ObjectAddress::whole(TEXT_SEARCH_DICTIONARY_CLASS, dict.oid),
                ObjectAddress::whole(TEXT_SEARCH_TEMPLATE_CLASS, dict.template_oid),
                DependencyKind::Normal,
            );
        }
    }
}

pub(super) fn describe(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    address: ObjectAddress,
) -> Result<Option<String>, SQLError> {
    let oid = address.object_id;
    if let Some(kind) = TextSearchObjectKind::from_address(address) {
        let Some(object) = objects.text_search_definitions.object(address) else {
            return Ok(None);
        };
        let control = ProductionControl::uncontrolled();
        let resolution = context
            .session
            .relation_name_resolution_with_control(&control)?;
        let catalog = context.catalog.refreshed_catalog_snapshot()?;
        let visible = first_visible_oid(&catalog, &resolution, &control, |schema| {
            Ok(match kind {
                TextSearchObjectKind::Configuration => objects
                    .text_search_configuration_names
                    .get(schema)
                    .and_then(|names| names.get(object.name))
                    .copied(),
                TextSearchObjectKind::Dictionary => (schema == object.schema).then_some(oid),
            })
        })? == Some(oid);
        let name = if visible {
            uqa_sql::expr::quote_ident(object.name)
        } else {
            uqa_core::RelationIdentity::new(object.schema, object.name).qualified_name()
        };
        return Ok(Some(format!("{} {name}", kind.description())));
    }
    let Some((kind, name)) = (match address.class_id {
        TEXT_SEARCH_PARSER_CLASS => {
            (oid == DEFAULT_PARSER.oid).then_some(("parser", DEFAULT_PARSER.name))
        }
        TEXT_SEARCH_TEMPLATE_CLASS => TEMPLATES
            .iter()
            .find(|template| template.oid == oid)
            .map(|template| ("template", template.name)),
        _ => None,
    }) else {
        return Ok(None);
    };
    Ok(Some(format!("text search {kind} {name}")))
}
