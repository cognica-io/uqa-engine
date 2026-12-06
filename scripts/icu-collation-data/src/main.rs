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
    dynutil::UpcastDataPayload,
    export::{DataExporter, ExportMarker},
    DataIdentifierCow, DataMarker, DataMarkerInfo, DataPayload,
};
use icu_provider_blob::export::BlobExporter;
use std::{collections::BTreeSet, error::Error, path::Path};

mod archive;
#[path = "../../../crates/uqa-sql/src/expr/collation/profiles.rs"]
mod profiles;
use profiles::CollationProperty;

struct Package<'a> {
    exporter: BlobExporter<'a>,
    markers: BTreeSet<DataMarkerInfo>,
}

impl Package<'_> {
    fn put<M: DataMarker>(
        &mut self,
        id: &DataIdentifierCow<'_>,
        data: M::DataStruct,
    ) -> Result<(), Box<dyn Error>>
    where
        ExportMarker: UpcastDataPayload<M>,
    {
        let payload = ExportMarker::upcast(DataPayload::<M>::from_owned(data));
        self.exporter
            .put_payload(M::INFO, id.as_borrowed(), &payload)?;
        self.markers.insert(M::INFO);
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [archive, output] = args.as_slice() else {
        return Err("usage: uqa-icu-collation-data ICU_EXPORT.zip OUTPUT.postcard".into());
    };
    let mut archive = archive::Archive::open(Path::new(archive))?;
    let mut bytes = Vec::new();
    export(&mut archive, &mut bytes)?;
    std::fs::write(output, bytes)?;
    Ok(())
}

fn export(archive: &mut archive::Archive, bytes: &mut Vec<u8>) -> Result<(), Box<dyn Error>> {
    let mut package = Package {
        exporter: BlobExporter::new_with_sink(Box::new(bytes)),
        markers: BTreeSet::new(),
    };
    for (profile, source) in profiles::CollationProfile::all() {
        let id = profile.data_id()?;
        if id == DataIdentifierCow::default() {
            package.put::<CollationRootV1>(&id, archive.collation(source)?)?;
            package.put::<CollationJamoV1>(&id, archive.read(source, "jamo")?)?;
            package.put::<CollationDiacriticsV1>(&id, archive.read(source, "dia")?)?;
            package.put::<CollationSpecialPrimariesV1>(&id, archive.read(source, "prim")?)?;
        }
        let properties = profile.properties()?;
        if properties.contains(CollationProperty::Tailoring) {
            package.put::<CollationTailoringV1>(&id, archive.collation(source)?)?;
        }
        if properties.contains(CollationProperty::Reordering) {
            package.put::<CollationReorderingV1>(&id, archive.read(source, "reord")?)?;
        }
        if properties.contains(CollationProperty::Diacritics) {
            package.put::<CollationDiacriticsV1>(&id, archive.read(source, "dia")?)?;
        }
    }
    for marker in package.markers {
        package.exporter.flush(marker, Default::default())?;
    }
    package.exporter.close()?;
    Ok(())
}
