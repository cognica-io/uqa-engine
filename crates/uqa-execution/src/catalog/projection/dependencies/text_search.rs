//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text search objects reference their namespace, parser, dictionary chain and template.

use super::{CatalogObjects, DependencyBuilder, References};
use crate::catalog::{context::CatalogContext, projection::NamespacedObject, CatalogReadView};
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    catalog::{
        dependencies::{
            DependencyKind, ObjectAddress, TEXT_SEARCH_CONFIG_CLASS, TEXT_SEARCH_DICTIONARY_CLASS,
            TEXT_SEARCH_PARSER_CLASS, TEXT_SEARCH_TEMPLATE_CLASS,
        },
        text_search::{
            CONFIGURATIONS, DEFAULT_PARSER_OID, SIMPLE_CONFIGURATION_OID, SIMPLE_DICTIONARY_OID,
            SNOWBALL_TEMPLATE_OID, TEMPLATES,
        },
    },
    SQLError,
};

impl CatalogObjects {
    pub(super) fn collect_text_search(&mut self, catalog: &CatalogReadView) {
        let configurations = &catalog.snapshot().definitions.text_search_configurations;
        for cfg in configurations
            .configurations()
            .filter(|cfg| cfg.oid != SIMPLE_CONFIGURATION_OID)
        {
            self.unpin(ObjectAddress::whole(TEXT_SEARCH_CONFIG_CLASS, cfg.oid));
        }
        self.text_search_configurations = configurations.as_ref().clone();
        for dict in CONFIGURATIONS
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
            .text_search_configurations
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
        for dict in CONFIGURATIONS.iter().map(|cfg| &cfg.dictionary) {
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
    let Some((kind, name)) = (match address.class_id {
        TEXT_SEARCH_CONFIG_CLASS => {
            if let Some(cfg) = objects.text_search_configurations.configuration(oid) {
                let control = ProductionControl::uncontrolled();
                let local = [cfg.name.to_string()];
                let visible = NamespacedObject::Configuration
                    .lookup(context, &local, true, &control)?
                    == Some(i64::from(oid));
                let name = if visible {
                    uqa_sql::expr::quote_ident(cfg.name)
                } else {
                    cfg.identity().qualified_name()
                };
                return Ok(Some(format!("text search configuration {name}")));
            }
            None
        }
        TEXT_SEARCH_DICTIONARY_CLASS => CONFIGURATIONS
            .iter()
            .map(|cfg| &cfg.dictionary)
            .find(|dict| dict.oid == oid)
            .map(|dict| ("dictionary", dict.name)),
        TEXT_SEARCH_PARSER_CLASS => (oid == DEFAULT_PARSER_OID).then_some(("parser", "default")),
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
