//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Package the ICU 76.1 collation resources selected by the installed SQL locales.

use icu_collator::provider::{
    CollationDiacriticsV1, CollationJamoV1, CollationReorderingV1, CollationRootV1,
    CollationSpecialPrimariesV1, CollationTailoringV1,
};
use icu_provider::{
    export::{DataExporter, ExportMarker},
    DataIdentifierCow, DataLocale, DataMarker, DataRequest, DynamicDataProvider,
};
use icu_provider_blob::export::BlobExporter;
use icu_provider_source::{CollationRootHan, SourceDataProvider};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, error::Error, fs::File, path::Path};

const PROFILES: &str =
    include_str!("../../../crates/uqa-sql/src/expr/collation/icu76-profiles.tsv");

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [archive, output] = args.as_slice() else {
        return Err("usage: uqa-icu-collation-data ICU_EXPORT.zip OUTPUT.postcard".into());
    };
    let mut digest = Sha256::new();
    std::io::copy(&mut File::open(archive)?, &mut digest)?;
    let actual = format!("{:x}", digest.finalize());
    if actual != "3d966342251393c53141fa6a5537ef7024b1f2ff1fe18a3f1c6e51aced67a11f" {
        return Err(format!("unexpected ICU 76.1 archive SHA-256 {actual}").into());
    }
    let source = SourceDataProvider::new_custom()
        .with_collation_root_han(CollationRootHan::Unihan)
        .with_icuexport(Path::new(archive))?;
    let mut ids = BTreeSet::new();
    for marker in [
        CollationRootV1::INFO,
        CollationJamoV1::INFO,
        CollationDiacriticsV1::INFO,
        CollationSpecialPrimariesV1::INFO,
    ] {
        ids.insert((marker, DataIdentifierCow::default()));
    }
    for line in PROFILES.lines() {
        let (locale, properties) = line.split_once('\t').unwrap_or((line, ""));
        let id = DataIdentifierCow::from_locale(locale.parse::<DataLocale>()?);
        for property in properties.split_ascii_whitespace() {
            let marker = match property {
                "tailoring" => CollationTailoringV1::INFO,
                "reordering" => CollationReorderingV1::INFO,
                "diacritics" => CollationDiacriticsV1::INFO,
                "normalization" | "upper-first" | "backward-secondary" | "shift-punctuation"
                | "lithuanian-dot" => continue,
                name => return Err(format!("unknown collation property {name}").into()),
            };
            ids.insert((marker, id.clone()));
        }
    }
    let mut exporter = BlobExporter::new_with_sink(Box::new(File::create(output)?));
    let mut markers = BTreeSet::new();
    for (marker, id) in &ids {
        let request = DataRequest {
            id: id.as_borrowed(),
            ..Default::default()
        };
        let data = <SourceDataProvider as DynamicDataProvider<ExportMarker>>::load_data(
            &source, *marker, request,
        )?;
        exporter.put_payload(*marker, request.id, &data.payload)?;
        markers.insert(*marker);
    }
    for marker in markers {
        exporter.flush(marker, Default::default())?;
    }
    exporter.close()?;
    Ok(())
}
