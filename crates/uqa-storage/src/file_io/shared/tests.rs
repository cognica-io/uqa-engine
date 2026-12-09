//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::Table;
use std::{
    path::Path,
    sync::{mpsc::sync_channel, Arc},
};
use uqa_core::{
    io_usage::active::{
        ActiveFileIO, FileIOState, FileOperation, FileTransfer, FileTransferFlags, SharedFileSlots,
    },
    memory::ProductionControl,
};

#[test]
fn a_failed_publication_preserves_the_transfer_and_only_affects_its_live_observation() {
    use crate::file_io::DatabaseFileIO;
    use std::{
        fs::File,
        io::{self, Read},
        sync::atomic::{AtomicBool, Ordering},
    };
    use uqa_core::{
        io_usage::active::{ActiveIORegistry, FileObservationError, PublishedFileSlot},
        memory::Produced,
    };

    struct Publisher {
        table: Table,
        first: AtomicBool,
    }
    impl SharedFileSlots for Publisher {
        fn allocate(&self) -> io::Result<Box<dyn PublishedFileSlot>> {
            if self.first.swap(false, Ordering::Relaxed) {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            self.table.allocate()
        }
        fn snapshot(
            &self,
            control: &ProductionControl<'_>,
        ) -> Result<Produced<Vec<ActiveFileIO>>, FileObservationError> {
            self.table.snapshot(control)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path: Arc<Path> = dir.path().join("database").into();
    std::fs::write(&path, b"ab").unwrap();
    let mut file = File::open(&path).unwrap();
    let registry = Arc::new(ActiveIORegistry::with_shared_slots(Arc::new(Publisher {
        table: Table::new(&path),
        first: AtomicBool::new(true),
    })));
    let io = DatabaseFileIO {
        path,
        registry: registry.clone(),
    };
    let snapshot = || registry.snapshot(&ProductionControl::uncontrolled());
    for (offset, expected) in [b'a', b'b'].into_iter().enumerate() {
        let mut buffer = [0];
        let transferred = io.transfer(FileOperation::Read, offset as u64, 1, || {
            if offset == 0 {
                assert!(matches!(snapshot(), Err(FileObservationError::Native(e)) if e.kind() == io::ErrorKind::WouldBlock));
            } else {
                assert_eq!(snapshot().unwrap().into_parts().0.len(), 1);
            }
            file.read(&mut buffer)
        }).unwrap();
        assert_eq!((transferred, buffer), (1, [expected]));
        assert!(snapshot().unwrap().into_parts().0.is_empty());
    }
}

#[test]
fn peer_snapshots_keep_metadata_and_paths_together_until_the_owner_retires() {
    let directory = tempfile::tempdir().unwrap();
    let main: Arc<Path> = directory.path().join("engine.db").into();
    let temp: Arc<Path> = directory.path().join("rewrite.tmp").into();
    let publisher = Table::new(&main);
    let observer = Table::new(&main);
    let unit = ProductionControl::uncontrolled();
    let mut slot = publisher.allocate().unwrap();
    let id = slot.id();
    let initial = slot.first_generation();
    let (ready, start) = sync_channel(0);
    let (seen, release) = sync_channel(0);
    let snapshot = || observer.snapshot(&unit).unwrap().into_parts().0;
    let check = |rows: Vec<ActiveFileIO>| {
        for row in rows {
            assert_eq!(row.id, id);
            assert_eq!(row.pid, Some(71));
            if let Some(transfer) = row.transfer {
                let n = row.generation - initial;
                assert_eq!(transfer.offset, n);
                assert_eq!(transfer.length as u64, n + 1);
                assert_eq!(
                    transfer.path,
                    if n & 1 == 0 {
                        main.clone()
                    } else {
                        temp.clone()
                    }
                );
            } else {
                assert_eq!(row.state, FileIOState::HandedOut);
            }
        }
    };
    let last = 511;
    std::thread::scope(|scope| {
        let slot = &mut slot;
        let main = Arc::clone(&main);
        let temp = Arc::clone(&temp);
        let worker = scope.spawn(move || {
            for n in 0..=last {
                let mut row = ActiveFileIO {
                    id,
                    pid: Some(71),
                    generation: initial + n,
                    state: FileIOState::HandedOut,
                    transfer: None,
                };
                slot.publish(&row).unwrap();
                row.transfer = Some(FileTransfer {
                    path: if n & 1 == 0 {
                        main.clone()
                    } else {
                        temp.clone()
                    },
                    operation: FileOperation::Read,
                    offset: n,
                    length: n as usize + 1,
                    handle_data_len: 0,
                    flags: FileTransferFlags {
                        synchronous: true,
                        local_memory: true,
                        buffered: true,
                    },
                });
                row.state = FileIOState::Defined;
                slot.publish(&row).unwrap();
                row.state = FileIOState::Submitted;
                slot.publish(&row).unwrap();
                if n == 0 {
                    ready.send(()).unwrap();
                    release.recv().unwrap();
                }
                if n < last {
                    slot.clear().unwrap();
                }
            }
        });
        start.recv().unwrap();
        let first = snapshot();
        assert_eq!(first.len(), 1);
        check(first);
        seen.send(()).unwrap();
        while !worker.is_finished() {
            check(snapshot());
        }
        worker.join().unwrap();
    });
    assert_eq!(snapshot()[0].generation, initial + last);
    drop(slot);
    assert!(snapshot().is_empty());
    let next = observer.allocate().unwrap();
    assert_eq!(next.id(), id);
    assert_eq!(next.first_generation(), initial + last + 1);
}
