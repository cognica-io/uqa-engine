//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Installed `PostgreSQL` text search objects and the default parser's dictionary mappings.

pub mod definitions;

use crate::ast::TextSearchObjectKind;
use crate::catalog::dependencies::{
    ObjectAddress, TEXT_SEARCH_CONFIG_CLASS, TEXT_SEARCH_DICTIONARY_CLASS,
};

impl TextSearchObjectKind {
    pub const fn class_id(self) -> u32 {
        match self {
            Self::Configuration => TEXT_SEARCH_CONFIG_CLASS,
            Self::Dictionary => TEXT_SEARCH_DICTIONARY_CLASS,
        }
    }

    pub const fn address(self, oid: u32) -> ObjectAddress {
        ObjectAddress::whole(self.class_id(), oid)
    }

    pub const fn from_address(address: ObjectAddress) -> Option<Self> {
        match (address.class_id, address.sub_id) {
            (TEXT_SEARCH_CONFIG_CLASS, 0) => Some(Self::Configuration),
            (TEXT_SEARCH_DICTIONARY_CLASS, 0) => Some(Self::Dictionary),
            _ => None,
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Configuration => "text search configuration",
            Self::Dictionary => "text search dictionary",
        }
    }

    pub const fn pinned_oid(self) -> u32 {
        match self {
            Self::Configuration => SIMPLE_CONFIGURATION_OID,
            Self::Dictionary => SIMPLE_DICTIONARY_OID,
        }
    }

    pub fn is_installed(self, oid: u32) -> bool {
        match self {
            Self::Configuration => CONFIGURATIONS.iter().any(|cfg| cfg.oid == oid),
            Self::Dictionary => CONFIGURATIONS.iter().any(|cfg| cfg.dictionary.oid == oid),
        }
    }
}

pub const DEFAULT_PARSER_OID: u32 = 3722;
pub const SIMPLE_TEMPLATE_OID: u32 = 3727;
pub const SNOWBALL_TEMPLATE_OID: u32 = 13_234;
pub const SIMPLE_CONFIGURATION_OID: u32 = 3748;
pub const SIMPLE_DICTIONARY_OID: u32 = 3765;
const ENGLISH_DICTIONARY_OID: u32 = 13_247;

pub const TOKEN_COLUMNS: &[&str] = &["tokid", "alias", "description"];

/// Token IDs are the one-based positions in the default parser's lextype table.
pub fn default_token_types() -> impl Iterator<Item = (i32, &'static str, &'static str)> {
    const TYPES: &[(&str, &str)] = &[
        ("asciiword", "Word, all ASCII"),
        ("word", "Word, all letters"),
        ("numword", "Word, letters and digits"),
        ("email", "Email address"),
        ("url", "URL"),
        ("host", "Host"),
        ("sfloat", "Scientific notation"),
        ("version", "Version number"),
        ("hword_numpart", "Hyphenated word part, letters and digits"),
        ("hword_part", "Hyphenated word part, all letters"),
        ("hword_asciipart", "Hyphenated word part, all ASCII"),
        ("blank", "Space symbols"),
        ("tag", "XML tag"),
        ("protocol", "Protocol head"),
        ("numhword", "Hyphenated word, letters and digits"),
        ("asciihword", "Hyphenated word, all ASCII"),
        ("hword", "Hyphenated word, all letters"),
        ("url_path", "URL path"),
        ("file", "File or path name"),
        ("float", "Decimal notation"),
        ("int", "Signed integer"),
        ("uint", "Unsigned integer"),
        ("entity", "XML entity"),
    ];
    (1..)
        .zip(TYPES)
        .map(|(id, &(alias, description))| (id, alias, description))
}

pub struct TextSearchTemplate {
    pub oid: u32,
    pub name: &'static str,
    pub init: u32,
    pub lexize: u32,
}

pub const TEMPLATES: &[TextSearchTemplate] = &[
    TextSearchTemplate {
        oid: SIMPLE_TEMPLATE_OID,
        name: "simple",
        init: 3725,
        lexize: 3726,
    },
    TextSearchTemplate {
        oid: 3730,
        name: "synonym",
        init: 3728,
        lexize: 3729,
    },
    TextSearchTemplate {
        oid: 3733,
        name: "ispell",
        init: 3731,
        lexize: 3732,
    },
    TextSearchTemplate {
        oid: 3742,
        name: "thesaurus",
        init: 3740,
        lexize: 3741,
    },
    TextSearchTemplate {
        oid: SNOWBALL_TEMPLATE_OID,
        name: "snowball",
        init: 13_232,
        lexize: 13_233,
    },
];

pub struct InstalledDictionary {
    pub oid: u32,
    pub name: &'static str,
    pub template_oid: u32,
    pub options: Option<&'static str>,
}

/// Each installation entry creates one dictionary and one configuration using the default parser.
pub struct InstalledConfiguration {
    pub oid: u32,
    pub name: &'static str,
    pub dictionary: InstalledDictionary,
    ascii_dictionary: u32,
}

impl InstalledConfiguration {
    /// Dictionary chosen for a token in the initial, single-dictionary mappings.
    pub const fn dictionary_for_token(&self, token_type: i32) -> Option<u32> {
        match token_type {
            1 | 11 | 16 => Some(self.ascii_dictionary),
            2 | 10 | 17 => Some(self.dictionary.oid),
            3..=9 | 15 | 18..=22 => Some(SIMPLE_DICTIONARY_OID),
            _ => None,
        }
    }
}

macro_rules! snowball {
    ($config:literal, $dict:expr, $language:literal $(, $stopwords:literal)?) => {
        snowball!($config, $dict, $language, ascii = $dict $(, $stopwords)?)
    };
    ($config:literal, $dict:expr, $language:literal, ascii = $ascii:expr $(, $stopwords:literal)?) => {
        InstalledConfiguration {
            oid: $config,
            name: $language,
            dictionary: InstalledDictionary {
                oid: $dict,
                name: concat!($language, "_stem"),
                template_oid: SNOWBALL_TEMPLATE_OID,
                options: Some(concat!("language = '", $language, "'" $(, ", stopwords = '", $stopwords, "'")?)),
            },
            ascii_dictionary: $ascii,
        }
    };
}

pub const CONFIGURATIONS: &[InstalledConfiguration] = &[
    InstalledConfiguration {
        oid: SIMPLE_CONFIGURATION_OID,
        name: "simple",
        dictionary: InstalledDictionary {
            oid: SIMPLE_DICTIONARY_OID,
            name: "simple",
            template_oid: SIMPLE_TEMPLATE_OID,
            options: None,
        },
        ascii_dictionary: SIMPLE_DICTIONARY_OID,
    },
    snowball!(13_236, 13_235, "arabic"),
    snowball!(13_238, 13_237, "armenian"),
    snowball!(13_240, 13_239, "basque"),
    snowball!(13_242, 13_241, "catalan"),
    snowball!(13_244, 13_243, "danish", "danish"),
    snowball!(13_246, 13_245, "dutch", "dutch"),
    snowball!(13_248, ENGLISH_DICTIONARY_OID, "english", "english"),
    snowball!(13_250, 13_249, "estonian"),
    snowball!(13_252, 13_251, "finnish", "finnish"),
    snowball!(13_254, 13_253, "french", "french"),
    snowball!(13_256, 13_255, "german", "german"),
    snowball!(13_258, 13_257, "greek"),
    snowball!(13_260, 13_259, "hindi", ascii = ENGLISH_DICTIONARY_OID),
    snowball!(13_262, 13_261, "hungarian", "hungarian"),
    snowball!(13_264, 13_263, "indonesian"),
    snowball!(13_266, 13_265, "irish"),
    snowball!(13_268, 13_267, "italian", "italian"),
    snowball!(13_270, 13_269, "lithuanian"),
    snowball!(13_272, 13_271, "nepali", "nepali"),
    snowball!(13_274, 13_273, "norwegian", "norwegian"),
    snowball!(13_276, 13_275, "portuguese", "portuguese"),
    snowball!(13_278, 13_277, "romanian"),
    snowball!(
        13_280,
        13_279,
        "russian",
        ascii = ENGLISH_DICTIONARY_OID,
        "russian"
    ),
    snowball!(13_282, 13_281, "serbian"),
    snowball!(13_284, 13_283, "spanish", "spanish"),
    snowball!(13_286, 13_285, "swedish", "swedish"),
    snowball!(13_288, 13_287, "tamil"),
    snowball!(13_290, 13_289, "turkish", "turkish"),
    snowball!(13_292, 13_291, "yiddish"),
];
