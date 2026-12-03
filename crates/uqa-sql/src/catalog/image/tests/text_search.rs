//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{
    ast::TextSearchObjectKind::{Configuration, Dictionary},
    catalog::{
        dependencies::{ObjectAddress, TEXT_SEARCH_PARSER_CLASS},
        text_search::{
            definitions::{TextSearchChange, TextSearchDefinitions},
            CONFIGURATIONS, SIMPLE_DICTIONARY_OID,
        },
    },
};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};

#[test]
fn restored_dictionary_removals_require_the_installed_object_in_its_own_catalog() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let dictionary = CONFIGURATIONS[1].dictionary.oid;
    for (key, valid) in [
        (Dictionary.address(dictionary), true),
        (Configuration.address(dictionary), false),
        (
            ObjectAddress::whole(TEXT_SEARCH_PARSER_CLASS, dictionary),
            false,
        ),
        (Dictionary.address(SIMPLE_DICTIONARY_OID), false),
        (Dictionary.address(100_000), false),
    ] {
        let mut stored = TextSearchDefinitions::with_budget(&memory);
        let from_metadata = stored.read_stored(key, "null", &control);
        let mut source = TextSearchDefinitions::with_budget(&memory);
        source.insert(key, TextSearchChange::Removed).unwrap();
        let mut bytes = Vec::new();
        source
            .capture(&control)
            .unwrap()
            .write_image(&mut bytes, &token)
            .unwrap();
        let from_image = TextSearchDefinitions::read_image(&mut bytes.as_slice(), &memory, &token);
        if valid {
            from_metadata.unwrap();
            let image = from_image.unwrap();
            assert!(image.dictionary(dictionary).is_none());
            assert!(stored.dictionary(dictionary).is_none());
            assert!(stored.configuration(CONFIGURATIONS[1].oid).is_some());
        } else {
            for error in [from_metadata.err(), from_image.err()] {
                assert_eq!(error.unwrap().sqlstate(), Some("XX001"), "{key:?}");
            }
            assert!(stored.is_empty());
        }
    }
}
