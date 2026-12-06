//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read the ICU4C export into the public ICU4X types used by SQL.

use icu_collator::provider::CollationData;
use icu_collections::codepointtrie::toml::CodePointTrieToml;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs::File,
    io::{Read, Seek},
    path::Path,
};
use zip::ZipArchive;

pub struct Archive(ZipArchive<File>);

impl Archive {
    pub fn open(path: &Path) -> Result<Self, Box<dyn Error>> {
        let mut input = File::open(path)?;
        let mut digest = Sha256::new();
        std::io::copy(&mut input, &mut digest)?;
        let actual = format!("{:x}", digest.finalize());
        if actual != "3d966342251393c53141fa6a5537ef7024b1f2ff1fe18a3f1c6e51aced67a11f" {
            return Err(format!("unexpected ICU 76.1 archive SHA-256 {actual}").into());
        }
        input.rewind()?;
        Ok(Self(ZipArchive::new(input)?))
    }

    pub fn read<T: Deserialize<'static>>(
        &mut self,
        resource: &str,
        table: &str,
    ) -> Result<T, Box<dyn Error>> {
        let path = format!("collation/unihan/{resource}_{table}.toml");
        let mut text = String::new();
        self.0.by_name(&path)?.read_to_string(&mut text)?;
        let value = text
            .parse::<toml::Value>()
            .map_err(|e| format!("{path}: {e}"))?;
        T::deserialize(value).map_err(|e| format!("{path}: {e}").into())
    }

    pub fn collation(&mut self, resource: &str) -> Result<CollationData<'static>, Box<dyn Error>> {
        #[derive(Deserialize)]
        struct ExportedCollation {
            trie: CodePointTrieToml,
            contexts: Vec<u16>,
            ce32s: Vec<u32>,
            // ICU writes the bits of each 64-bit collation element as a signed TOML integer.
            ces: Vec<i64>,
        }

        let data: ExportedCollation = self.read(resource, "data")?;
        Ok(CollationData {
            trie: (&data.trie).try_into()?,
            contexts: data.contexts.into_iter().collect(),
            ce32s: data.ce32s.into_iter().collect(),
            ces: data.ces.into_iter().map(|element| element as u64).collect(),
        })
    }
}
