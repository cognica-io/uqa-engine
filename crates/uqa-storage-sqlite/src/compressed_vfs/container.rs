//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Append-only compressed-container lifecycle, chunk cache, and compaction.

use super::{
    allocate_payload, build_entry, build_header, chunk_aad, chunk_payload_tag,
    commit_authentication_tag, compress_chunk, decompress_chunk, fill_random, fs, invalid_data,
    keys_from_key, parse_header, scan_committed_records, scan_committed_records_after,
    usize_to_u64, verify_header_authentication, Aead, AuthenticatedChunkRecord, BTreeMap,
    ChunkCache, ChunkEntry, CommittedState, ContainerDataFile, ContainerFile, ContainerFileCursor,
    File, Header, HeaderMetadata, OpenOptions, OpenOptionsEntry, Payload, Read, ResumePoint,
    SQLiteCompressedContainerAnchor, Seek, SeekFrom, Write, AEAD_TAG_LEN, AUTH_TAG_LEN,
    CHUNK_AUTHENTICATED, CHUNK_COMMIT, CHUNK_COMPRESSED, CHUNK_ENCRYPTED, CLEAN_CHUNK_CACHE_BYTES,
    COMMIT_CHUNK_ID, DIRTY_CHUNK_PUBLISH_BYTES, ENTRY_SIZE, FILE_ID_LEN, FLAG_ENCRYPTED,
    HEADER_SIZE, NONCE_LEN, SALT_LEN,
};

impl ContainerFile {
    pub(super) fn open(
        path: impl Into<super::data_file::DataFilePath>,
        options: OpenOptionsEntry,
    ) -> std::io::Result<Self> {
        let path = path.into();
        if path.exists() && path.metadata()?.len() > 0 {
            return Self::load(path, options.key.as_deref());
        }
        let OpenOptionsEntry {
            compression, key, ..
        } = options;
        let mut salt = [0_u8; SALT_LEN];
        if key.is_some() {
            fill_random(&mut salt)?;
        }
        let mut file_id = [0_u8; FILE_ID_LEN];
        fill_random(&mut file_id)?;
        let keys = key
            .as_deref()
            .map(|key| keys_from_key(key, &salt))
            .transpose()?;
        Ok(Self {
            path,
            committed_file: None,
            live_anchor: None,
            logical_len: 0,
            append_offset: usize_to_u64(HEADER_SIZE, "container header size")?,
            chunks: BTreeMap::new(),
            cache: ChunkCache::new(CLEAN_CHUNK_CACHE_BYTES),
            dirty_publish_bytes: DIRTY_CHUNK_PUBLISH_BYTES,
            compression,
            keys,
            initial_key: key.as_deref().map(uqa_storage::StorageEncryptionKey::new),
            salt,
            file_id,
            generation: 0,
            state_tag: [0_u8; AUTH_TAG_LEN],
            committed_file_len: 0,
            dirty_header: false,
        })
    }

    pub(super) fn load(
        path: impl Into<super::data_file::DataFilePath>,
        key: Option<&str>,
    ) -> std::io::Result<Self> {
        let path = path.into();
        let source = ContainerDataFile::new(File::open(&path)?, &path);
        let mut file = source.cursor();
        let mut header_bytes = [0_u8; HEADER_SIZE];
        file.read_exact(&mut header_bytes)?;
        let header = parse_header(&header_bytes)?;
        let chunk_size = header.compression.chunk_size().map_err(invalid_data)?;
        let keys = key
            .map(|key| keys_from_key(key, &header.salt))
            .transpose()?;
        verify_header_authentication(
            &header_bytes,
            &header,
            keys.as_ref().map(|keys| &keys.mac_key),
        )?;
        let committed_file_len = file.metadata()?.len();
        let committed = scan_committed_records(&mut file, &header, keys.as_ref(), chunk_size)?;
        Ok(Self {
            path,
            committed_file: Some(source),
            live_anchor: None,
            logical_len: committed.logical_len,
            append_offset: committed.end_offset,
            chunks: committed.chunks,
            cache: ChunkCache::new(CLEAN_CHUNK_CACHE_BYTES),
            dirty_publish_bytes: DIRTY_CHUNK_PUBLISH_BYTES,
            compression: header.compression,
            keys,
            initial_key: None,
            salt: header.salt,
            file_id: header.file_id,
            generation: committed.generation,
            state_tag: committed.state_tag,
            committed_file_len,
            dirty_header: false,
        })
    }

    /// Bound the decompressed clean chunks this handle retains and the changed
    /// chunks it holds before publishing them.
    pub(super) fn set_memory_limits(
        &mut self,
        clean_cache_bytes: usize,
        dirty_publish_bytes: usize,
    ) {
        self.cache.set_clean_budget(clean_cache_bytes);
        self.dirty_publish_bytes = dirty_publish_bytes;
    }

    pub(super) fn authenticated_anchor(&self) -> SQLiteCompressedContainerAnchor {
        SQLiteCompressedContainerAnchor {
            database_id: self.file_id,
            generation: self.generation,
            state_tag: self.state_tag,
        }
    }

    pub(super) fn require_trusted_anchor(
        &self,
        trusted: SQLiteCompressedContainerAnchor,
    ) -> std::io::Result<()> {
        let current = self.authenticated_anchor();
        if current.database_id != trusted.database_id {
            return Err(invalid_data(
                "compressed container identity does not match the trusted anchor",
            ));
        }
        if current.generation != trusted.generation {
            return Err(invalid_data(format!(
                "compressed container generation {} does not match trusted generation {}",
                current.generation, trusted.generation
            )));
        }
        if current.state_tag != trusted.state_tag {
            return Err(invalid_data(
                "compressed container state does not match the trusted anchor",
            ));
        }
        Ok(())
    }

    /// Reload the latest committed container map after acquiring the main-file lock. Each `SQLite` connection owns its own VFS handle, so an unlocked handle must discard cached chunks and observe commits appended by another connection before `SQLite` reads the database header again.
    pub(super) fn refresh_committed_state(&mut self) -> std::io::Result<()> {
        let Some(anchor) = self.live_anchor.clone() else {
            return self.refresh_committed_state_inner();
        };
        let current = anchor
            .read()
            .map_err(|_| invalid_data("compressed container anchor poisoned"))?;
        self.refresh_committed_state_inner()?;
        let observed = self.authenticated_anchor();
        if current.is_none_or(|trusted| trusted == observed) {
            return Ok(());
        }
        // A reader holds SQLite's shared file lock during refresh. Only a changed trusted anchor needs publication. Recheck it under the write lock in case another reader already published it.
        drop(current);
        let mut current = anchor
            .write()
            .map_err(|_| invalid_data("compressed container anchor poisoned"))?;
        if let Some(trusted) = current.as_mut() {
            if observed.database_id != trusted.database_id
                || observed.generation <= trusted.generation
            {
                self.require_trusted_anchor(*trusted)?;
            }
            *trusted = observed;
        }
        Ok(())
    }

    fn refresh_committed_state_inner(&mut self) -> std::io::Result<()> {
        if self.cache.has_dirty() || self.dirty_header {
            return Err(invalid_data(
                "cannot refresh a compressed container with unflushed changes",
            ));
        }
        let metadata = match self.path.metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && self.generation == 0 => {
                return Ok(())
            }
            Err(error) => return Err(error),
        };
        if metadata.len() == 0 && self.generation == 0 {
            return Ok(());
        }
        if self.committed_file_len == 0 {
            // An opener of a missing/empty file has no durable identity yet. The first publisher chooses the identity and salt; authenticate its complete state with this handle's original credential before adopting it.
            let mut committed = Self::load(
                self.path.clone(),
                self.initial_key
                    .as_ref()
                    .map(uqa_storage::StorageEncryptionKey::expose_secret),
            )?;
            committed.live_anchor.clone_from(&self.live_anchor);
            committed.set_memory_limits(self.cache.clean_budget(), self.dirty_publish_bytes);
            *self = committed;
            return Ok(());
        }
        let source = ContainerDataFile::new(File::open(&self.path)?, &self.path);
        let mut file = source.cursor();
        let mut header_bytes = [0_u8; HEADER_SIZE];
        file.read_exact(&mut header_bytes)?;
        let header = parse_header(&header_bytes)?;
        verify_header_authentication(
            &header_bytes,
            &header,
            self.keys.as_ref().map(|keys| &keys.mac_key),
        )?;
        if header.file_id != self.file_id
            || header.salt != self.salt
            || header.compression != self.compression
        {
            return Err(invalid_data(
                "compressed container identity changed while the database was open",
            ));
        }
        if header.generation == self.generation
            && header.logical_len == self.logical_len
            && header.chunk_count == self.chunk_count()?
            && metadata.len() == self.committed_file_len
        {
            return Ok(());
        }
        let chunk_size = header.compression.chunk_size().map_err(invalid_data)?;
        let (committed, resumed) = self.read_committed_state(&mut file, &header, chunk_size)?;
        if committed.generation < self.generation {
            return Err(invalid_data(format!(
                "compressed container generation moved backwards from {} to {}",
                self.generation, committed.generation
            )));
        }
        if committed.generation == self.generation && committed.state_tag != self.state_tag {
            return Err(invalid_data(
                "compressed container state diverged at the current generation",
            ));
        }
        if committed.generation != self.generation
            || committed.logical_len != self.logical_len
            || committed.end_offset != self.append_offset
        {
            self.adopt_committed_state(committed, resumed)?;
        }
        self.committed_file_len = metadata.len();
        self.committed_file = Some(source);
        Ok(())
    }

    /// Reads the committed state of `file`, and whether it was read from this handle's own
    /// commit on. The file that still holds that commit at its offset was only appended to
    /// since, so the records after it are all there is to read. A compacted file is another
    /// file: it is read from its beginning.
    fn read_committed_state(
        &self,
        file: &mut ContainerFileCursor<'_>,
        header: &Header,
        chunk_size: usize,
    ) -> std::io::Result<(CommittedState, bool)> {
        if !self.holds_own_commit(file)? {
            let committed = scan_committed_records(file, header, self.keys.as_ref(), chunk_size)?;
            return Ok((committed, false));
        }
        let committed = scan_committed_records_after(
            file,
            header,
            self.keys.as_ref(),
            chunk_size,
            ResumePoint {
                offset: self.append_offset,
                generation: self.generation,
                state_tag: self.state_tag,
                logical_len: self.logical_len,
                chunk_count: self.chunk_count()?,
            },
        )?;
        Ok((committed, true))
    }

    fn adopt_committed_state(
        &mut self,
        committed: CommittedState,
        resumed: bool,
    ) -> std::io::Result<()> {
        if resumed {
            // Only the chunks the appended commits published differ from what this handle
            // holds: their records replace the ones it knew, and its other decoded chunks
            // stay valid.
            let surviving = usize_to_u64(committed.minimum_chunk_count, "surviving chunk count")?;
            self.chunks.retain(|chunk_id, _| *chunk_id < surviving);
            self.cache.retain_below(surviving);
            for (chunk_id, entry) in committed.chunks {
                self.cache.remove(chunk_id);
                self.chunks.insert(chunk_id, entry);
            }
        } else {
            self.chunks = committed.chunks;
            self.cache.clear();
        }
        self.logical_len = committed.logical_len;
        self.append_offset = committed.end_offset;
        self.generation = committed.generation;
        self.state_tag = committed.state_tag;
        Ok(())
    }

    /// Whether `file` holds this handle's last commit record, with its authentication tag,
    /// at the offset where this handle read or wrote it.
    fn holds_own_commit(&self, file: &mut ContainerFileCursor<'_>) -> std::io::Result<bool> {
        if self.generation == 0 {
            return Ok(false);
        }
        let encrypted = self.keys.is_some();
        let tag_len = if encrypted { AUTH_TAG_LEN } else { 0 };
        let record_len = usize_to_u64(ENTRY_SIZE + tag_len, "commit record length")?;
        let header_len = usize_to_u64(HEADER_SIZE, "container header size")?;
        let Some(offset) = self
            .append_offset
            .checked_sub(record_len)
            .filter(|offset| *offset >= header_len)
        else {
            return Ok(false);
        };
        if file.metadata()?.len() < self.append_offset {
            return Ok(false);
        }
        let mut record = [0_u8; ENTRY_SIZE + AUTH_TAG_LEN];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut record[..ENTRY_SIZE + tag_len])?;
        let expected = build_entry(&build_commit_entry(
            self.generation,
            self.logical_len,
            self.chunk_count()?,
            encrypted,
        )?)?;
        Ok(record[..ENTRY_SIZE] == expected
            && record[ENTRY_SIZE..ENTRY_SIZE + tag_len] == self.state_tag[..tag_len])
    }

    pub(super) fn flush(&mut self) -> std::io::Result<()> {
        if !self.cache.has_dirty() && !self.dirty_header {
            return Ok(());
        }
        let live_anchor = self.live_anchor.clone();
        let mut current = live_anchor
            .as_ref()
            .map(|anchor| anchor.write())
            .transpose()
            .map_err(|_| invalid_data("compressed container anchor poisoned"))?;
        if let Some(Some(trusted)) = current.as_deref() {
            self.require_trusted_anchor(*trusted)?;
        }
        let result = self.flush_inner();
        // Durable publication can precede a header or directory-sync error. Retain the same adopted state as the file owner on every return path.
        if let Some(Some(trusted)) = current.as_deref_mut() {
            *trusted = self.authenticated_anchor();
        }
        result
    }

    fn flush_inner(&mut self) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let next_generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid_data("container generation overflow"))?;
        let encrypted = self.keys.is_some();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)?;
        let source = ContainerDataFile::new(file, &self.path);
        let mut file = source.cursor();
        self.ensure_header(&mut file, encrypted)?;
        file.set_len(self.append_offset)?;
        file.seek(SeekFrom::Start(self.append_offset))?;
        let active_chunk_count = usize_to_u64(self.chunk_count()?, "active chunk count")?;
        self.cache.retain_below(active_chunk_count);
        let dirty_chunks = self.cache.dirty_ids();
        let mut append_offset = self.append_offset;
        let entry_size = usize_to_u64(ENTRY_SIZE, "container entry size")?;
        let mut pending_records = Vec::with_capacity(dirty_chunks.len());
        for chunk_id in dirty_chunks {
            let expected_len = self.expected_chunk_len(chunk_id)?;
            self.cache.get_mut(chunk_id, expected_len);
            let raw = self
                .cache
                .peek(chunk_id)
                .ok_or_else(|| invalid_data(format!("dirty chunk {chunk_id} is not cached")))?;
            let (entry, stored) =
                self.encode_chunk(chunk_id, raw, append_offset, next_generation)?;
            file.write_all(&build_entry(&entry)?)?;
            file.write_all(&stored)?;
            let allocated_len = usize_to_u64(entry.allocated_len, "chunk allocated length")?;
            append_offset = append_offset
                .checked_add(entry_size)
                .and_then(|offset| offset.checked_add(allocated_len))
                .ok_or_else(|| invalid_data("container append offset overflow"))?;
            let payload_tag = if encrypted {
                chunk_payload_tag(&stored)?
            } else {
                [0_u8; AEAD_TAG_LEN]
            };
            pending_records.push(AuthenticatedChunkRecord { entry, payload_tag });
        }
        let commit_offset = append_offset;
        let commit = build_commit_entry(
            next_generation,
            self.logical_len,
            self.chunk_count()?,
            encrypted,
        )?;
        file.write_all(&build_entry(&commit)?)?;
        let next_state_tag = if let Some(keys) = &self.keys {
            let tag = commit_authentication_tag(
                &keys.mac_key,
                &self.file_id,
                commit_offset,
                &commit,
                &self.state_tag,
                &pending_records,
            )?;
            file.write_all(&tag)?;
            tag
        } else {
            [0_u8; AUTH_TAG_LEN]
        };
        let commit_payload_len = usize_to_u64(
            commit.allocated_len,
            "container commit authentication tag length",
        )?;
        append_offset = append_offset
            .checked_add(entry_size)
            .and_then(|offset| offset.checked_add(commit_payload_len))
            .ok_or_else(|| invalid_data("container commit offset overflow"))?;
        file.flush()?;
        file.sync_all()?;
        self.generation = next_generation;
        self.state_tag = next_state_tag;
        self.append_offset = append_offset;
        self.committed_file_len = append_offset;
        self.initial_key = None;
        for record in pending_records {
            self.chunks.insert(record.entry.chunk_id, record.entry);
        }
        self.chunks
            .retain(|chunk_id, _| *chunk_id < active_chunk_count);
        self.cache.publish_dirty();
        self.dirty_header = false;
        let header_result = self
            .write_current_header(&mut file)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        // The committed chunk map has already been adopted; its source must follow it even when publishing the header reports an error.
        self.committed_file = Some(source);
        header_result?;
        self.compact_if_needed()?;
        Ok(())
    }

    pub(super) fn ensure_header(
        &self,
        file: &mut ContainerFileCursor<'_>,
        encrypted: bool,
    ) -> std::io::Result<()> {
        let header_size = usize_to_u64(HEADER_SIZE, "container header size")?;
        if file.metadata()?.len() >= header_size {
            return Ok(());
        }
        file.set_len(header_size)?;
        file.seek(SeekFrom::Start(0))?;
        let header_chunk_count = if self.generation == 0 {
            0
        } else {
            self.chunk_count()?
        };
        let header_logical_len = if self.generation == 0 {
            0
        } else {
            self.logical_len
        };
        file.write_all(&build_header(
            &self.header_metadata(
                if encrypted { FLAG_ENCRYPTED } else { 0 },
                header_chunk_count,
                header_logical_len,
                self.generation,
            ),
            self.keys.as_ref().map(|keys| &keys.mac_key),
        )?)
    }

    fn write_current_header(&self, file: &mut ContainerFileCursor<'_>) -> std::io::Result<()> {
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&build_header(
            &self.header_metadata(
                if self.keys.is_some() {
                    FLAG_ENCRYPTED
                } else {
                    0
                },
                self.chunk_count()?,
                self.logical_len,
                self.generation,
            ),
            self.keys.as_ref().map(|keys| &keys.mac_key),
        )?)
    }

    pub(super) fn header_metadata(
        &self,
        flags: u32,
        chunk_count: usize,
        logical_len: usize,
        generation: u64,
    ) -> HeaderMetadata {
        HeaderMetadata {
            flags,
            compression: self.compression,
            chunk_count,
            logical_len,
            generation,
            salt: self.salt,
            file_id: self.file_id,
        }
    }

    pub(super) fn encode_chunk(
        &self,
        chunk_id: u64,
        raw: &[u8],
        append_offset: u64,
        generation: u64,
    ) -> std::io::Result<(ChunkEntry, Vec<u8>)> {
        let compressed = compress_chunk(self.compression, raw)?;
        let mut flags = 0_u32;
        let mut stored = if compressed.len() < raw.len() {
            flags |= CHUNK_COMPRESSED;
            compressed
        } else {
            raw.to_vec()
        };
        let mut nonce = [0_u8; NONCE_LEN];
        if self.keys.is_some() {
            flags |= CHUNK_ENCRYPTED;
            fill_random(&mut nonce)?;
        }
        let stored_len = stored
            .len()
            .checked_add(if self.keys.is_some() {
                super::AEAD_TAG_LEN
            } else {
                0
            })
            .ok_or_else(|| invalid_data("encrypted chunk length overflow"))?;
        let entry = ChunkEntry {
            chunk_id,
            offset: append_offset
                .checked_add(usize_to_u64(ENTRY_SIZE, "container entry size")?)
                .ok_or_else(|| invalid_data("chunk payload offset overflow"))?,
            stored_len,
            raw_len: raw.len(),
            flags,
            crc32: crc32fast::hash(raw),
            nonce,
            generation,
            allocated_len: stored_len,
        };
        if let Some(keys) = &self.keys {
            let aad = chunk_aad(&self.file_id, append_offset, &entry)?;
            stored = keys
                .cipher
                .encrypt(
                    (&nonce).into(),
                    Payload {
                        msg: &stored,
                        aad: &aad,
                    },
                )
                .map_err(|_| invalid_data("chunk encryption failed"))?;
        }
        if stored.len() != stored_len {
            return Err(invalid_data("encrypted chunk length mismatch"));
        }
        Ok((entry, stored))
    }

    pub(super) fn read_at(&mut self, offset: usize, dest: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.logical_len {
            dest.fill(0);
            return Ok(0);
        }
        let available = (self.logical_len - offset).min(dest.len());
        let chunk_size = self.compression.chunk_size().map_err(invalid_data)?;
        let mut copied = 0;
        while copied < available {
            let logical_offset = offset + copied;
            let chunk_id = usize_to_u64(logical_offset / chunk_size, "read chunk id")?;
            let chunk_offset = logical_offset % chunk_size;
            let copy_len = (available - copied).min(chunk_size - chunk_offset);
            let chunk = self.load_chunk(chunk_id)?;
            dest[copied..copied + copy_len]
                .copy_from_slice(&chunk[chunk_offset..chunk_offset + copy_len]);
            copied += copy_len;
        }
        dest[available..].fill(0);
        Ok(available)
    }

    pub(super) fn write_at(&mut self, offset: usize, source: &[u8]) -> std::io::Result<()> {
        if source.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(source.len())
            .ok_or_else(|| invalid_data("write offset overflow"))?;
        if end > self.logical_len {
            self.logical_len = end;
            self.dirty_header = true;
        }
        let chunk_size = self.compression.chunk_size().map_err(invalid_data)?;
        let mut copied = 0;
        while copied < source.len() {
            let logical_offset = offset + copied;
            let chunk_id = usize_to_u64(logical_offset / chunk_size, "write chunk id")?;
            let chunk_offset = logical_offset % chunk_size;
            let copy_len = (source.len() - copied).min(chunk_size - chunk_offset);
            let chunk = self.load_chunk(chunk_id)?;
            chunk[chunk_offset..chunk_offset + copy_len]
                .copy_from_slice(&source[copied..copied + copy_len]);
            self.cache.mark_dirty(chunk_id)?;
            copied += copy_len;
        }
        // SQLite writes a main database only under its exclusive lock, and its synced rollback journal restores every page that an unfinished or failed transaction changed. Publishing changed chunks before the transaction commits therefore keeps it atomic while bounding what this handle holds in memory; a journal container is written under the reserved lock that keeps other connections from treating it as hot.
        if self.cache.dirty_bytes() > self.dirty_publish_bytes {
            self.flush()?;
        }
        Ok(())
    }

    pub(super) fn truncate_to(&mut self, size: usize) -> std::io::Result<()> {
        if size == self.logical_len {
            return Ok(());
        }
        let old_len = self.logical_len;
        let old_chunk_count = self.chunk_count()?;
        self.logical_len = size;
        self.dirty_header = true;
        let new_chunk_count = self.chunk_count()?;
        let active_chunk_count = usize_to_u64(new_chunk_count, "active chunk count")?;
        self.chunks
            .retain(|chunk_id, _| *chunk_id < active_chunk_count);
        self.cache.retain_below(active_chunk_count);
        if size > 0 {
            let chunk_size = self.compression.chunk_size().map_err(invalid_data)?;
            let changed_chunk = if size < old_len && !size.is_multiple_of(chunk_size) {
                Some(usize_to_u64(new_chunk_count - 1, "changed chunk id")?)
            } else if old_len > 0 && !old_len.is_multiple_of(chunk_size) {
                Some(usize_to_u64(old_chunk_count - 1, "changed chunk id")?)
            } else if old_chunk_count == new_chunk_count {
                Some(usize_to_u64(new_chunk_count - 1, "changed chunk id")?)
            } else {
                None
            };
            if let Some(chunk_id) = changed_chunk {
                self.load_chunk(chunk_id)?;
                self.cache.mark_dirty(chunk_id)?;
            }
        }
        Ok(())
    }

    /// Borrow a chunk sized to the current logical length, decoding it from
    /// its committed record when this handle does not retain it.
    pub(super) fn load_chunk(&mut self, chunk_id: u64) -> std::io::Result<&mut [u8]> {
        let expected_len = self.expected_chunk_len(chunk_id)?;
        if self.cache.contains(chunk_id) {
            return self.cache.get_mut(chunk_id, expected_len).ok_or_else(|| {
                invalid_data(format!("chunk {chunk_id} disappeared from the cache"))
            });
        }
        let raw = self.read_chunk_from_disk(chunk_id)?;
        Ok(self.cache.insert_clean(chunk_id, raw))
    }

    pub(super) fn read_chunk_from_disk(&self, chunk_id: u64) -> std::io::Result<Vec<u8>> {
        let expected_len = self.expected_chunk_len(chunk_id)?;
        if expected_len == 0 {
            return Ok(Vec::new());
        }
        let Some(entry) = self.chunks.get(&chunk_id) else {
            return Ok(vec![0_u8; expected_len]);
        };
        // The pathname may already refer to a newer compacted file before SQLite acquires its first shared lock. Keep authenticated offsets bound to the file from which they were decoded.
        let mut file = self
            .committed_file
            .as_ref()
            .ok_or_else(|| invalid_data("committed chunk metadata has no retained source file"))?
            .cursor();
        file.seek(SeekFrom::Start(entry.offset))?;
        let mut payload = allocate_payload(entry.stored_len, "chunk stored payload")?;
        file.read_exact(&mut payload)?;
        if entry.flags & CHUNK_ENCRYPTED != 0 {
            let keys = self
                .keys
                .as_ref()
                .ok_or_else(|| invalid_data("encrypted chunk without key"))?;
            let record_offset = entry
                .offset
                .checked_sub(usize_to_u64(ENTRY_SIZE, "container entry size")?)
                .ok_or_else(|| invalid_data("chunk record offset underflow"))?;
            let aad = chunk_aad(&self.file_id, record_offset, entry)?;
            payload = keys
                .cipher
                .decrypt(
                    (&entry.nonce).into(),
                    Payload {
                        msg: &payload,
                        aad: &aad,
                    },
                )
                .map_err(|_| invalid_data("compressed container chunk authentication failed"))?;
        }
        let mut raw = if entry.flags & CHUNK_COMPRESSED != 0 {
            decompress_chunk(self.compression.codec, &payload, entry.raw_len)?
        } else {
            payload
        };
        if raw.len() != entry.raw_len {
            return Err(invalid_data("chunk raw length mismatch"));
        }
        if crc32fast::hash(&raw) != entry.crc32 {
            return Err(invalid_data("chunk checksum mismatch"));
        }
        if raw.len() > expected_len {
            raw.truncate(expected_len);
        } else {
            raw.resize(expected_len, 0);
        }
        Ok(raw)
    }

    pub(super) fn chunk_count(&self) -> std::io::Result<usize> {
        Ok(chunk_count_for(
            self.logical_len,
            self.compression.chunk_size().map_err(invalid_data)?,
        ))
    }

    pub(super) fn expected_chunk_len(&self, chunk_id: u64) -> std::io::Result<usize> {
        Ok(expected_chunk_len_for(
            self.logical_len,
            self.compression.chunk_size().map_err(invalid_data)?,
            usize::try_from(chunk_id).map_err(|_| invalid_data("chunk id exceeds usize"))?,
        ))
    }
}

pub(super) fn chunk_count_for(logical_len: usize, chunk_size: usize) -> usize {
    if logical_len == 0 {
        0
    } else {
        logical_len.div_ceil(chunk_size)
    }
}

fn expected_chunk_len_for(logical_len: usize, chunk_size: usize, chunk_id: usize) -> usize {
    let chunk_count = chunk_count_for(logical_len, chunk_size);
    if chunk_id >= chunk_count {
        return 0;
    }
    if chunk_id + 1 < chunk_count {
        return chunk_size;
    }
    logical_len - chunk_id * chunk_size
}

pub(super) fn build_commit_entry(
    generation: u64,
    logical_len: usize,
    chunk_count: usize,
    encrypted: bool,
) -> std::io::Result<ChunkEntry> {
    let authentication_len = if encrypted { AUTH_TAG_LEN } else { 0 };
    Ok(ChunkEntry {
        chunk_id: COMMIT_CHUNK_ID,
        offset: usize_to_u64(logical_len, "commit logical length")?,
        stored_len: authentication_len,
        raw_len: chunk_count,
        flags: CHUNK_COMMIT | if encrypted { CHUNK_AUTHENTICATED } else { 0 },
        crc32: 0,
        nonce: [0_u8; NONCE_LEN],
        generation,
        allocated_len: authentication_len,
    })
}
