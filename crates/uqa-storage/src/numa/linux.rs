//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{NUMAError, NUMATopology};
use crate::native_file::SharedFileMapping;
use std::{fs, io, ops::Range, ptr};
use uqa_core::QueryCancelled;

pub(super) fn system_message(errno: i32) -> Option<String> {
    let mut buffer = [0u8; 512];
    // SAFETY: strerror_r writes to this buffer of the supplied length.
    let result = unsafe { libc::strerror_r(errno, buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return None;
    }
    std::ffi::CStr::from_bytes_until_nul(&buffer)
        .ok()
        .map(|message| message.to_string_lossy().into_owned())
}

pub(super) fn available() -> bool {
    // SAFETY: all output pointers are null. This queries availability without changing policy.
    let result = unsafe {
        libc::syscall(
            libc::SYS_get_mempolicy,
            0usize,
            0usize,
            0usize,
            0usize,
            0usize,
        )
    };
    result >= 0
        || !matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM | libc::ENOSYS)
        )
}

pub(super) fn topology() -> Result<NUMATopology, NUMAError> {
    if !available() {
        return Err(NUMAError::Unavailable);
    }
    // libnuma uses node zero when sysfs has no node directory.
    let maximum = fs::read_dir("/sys/devices/system/node")
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_prefix("node")?
                .parse::<u32>()
                .ok()
        })
        .max()
        .unwrap_or(0);
    // SAFETY: sysconf takes no pointers.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_size = usize::try_from(size)
        .ok()
        .filter(|size| *size > 0)
        .ok_or_else(|| NUMAError::Inquiry(io::Error::last_os_error()))?;
    Ok(NUMATopology { maximum, page_size })
}

// Match the kernel's do_pages_stat chunk on 32-bit systems. PostgreSQL uses
// 1024 on 64-bit systems to bound latency between interrupt checks.
const QUERY_PAGES: usize = if usize::BITS == 32 { 16 } else { 1024 };

impl NUMATopology {
    fn count_pages(&self, sizes: &mut [u64], statuses: &[i32]) -> Result<(), NUMAError> {
        for &status in statuses {
            let node = if status == -libc::ENOENT {
                sizes.len() - 1
            } else {
                u32::try_from(status)
                    .ok()
                    .filter(|id| *id <= self.maximum)
                    .ok_or(NUMAError::Node {
                        maximum: self.maximum,
                        status,
                    })? as usize
            };
            sizes[node] += self.page_size as u64;
        }
        Ok(())
    }
}

impl SharedFileMapping {
    /// Count mapped page bytes by node, including a final bucket for unassigned pages.
    ///
    /// # Safety
    /// The caller must hold the file's exclusion lock and keep its validated extent
    /// intact for the whole call, including page faults.
    pub unsafe fn numa_page_bytes(
        &self,
        bytes: Range<u64>,
        topology: &NUMATopology,
        touch: bool,
        check: &dyn Fn() -> Result<(), QueryCancelled>,
    ) -> Result<Vec<u64>, NUMAError> {
        let page_size = topology.page_size;
        if bytes.is_empty() || bytes.end > self.mapped_len() as u64 {
            return Err(NUMAError::Inquiry(io::ErrorKind::InvalidInput.into()));
        }
        let mut sizes = vec![0u64; topology.node_count() + 1];
        let first = bytes.start as usize / page_size;
        let end = (bytes.end as usize).div_ceil(page_size);
        let mut pointers = [ptr::null_mut::<libc::c_void>(); QUERY_PAGES];
        let mut statuses = [-1i32; QUERY_PAGES];
        for begin in (first..end).step_by(QUERY_PAGES) {
            check()?;
            let count = (end - begin).min(QUERY_PAGES);
            for (index, pointer) in pointers[..count].iter_mut().enumerate() {
                // SAFETY: the page start is inside the validated live mapping.
                let address = unsafe { self.base_address().add((begin + index) * page_size) };
                if touch {
                    // SAFETY: external exclusion covers this byte; force a read fault without changing contents.
                    unsafe { ptr::read_volatile(address) };
                }
                *pointer = address.cast();
            }
            statuses[..count].fill(-1);
            // SAFETY: both arrays contain count elements. A null node array with
            // flags zero queries the calling process and never migrates pages.
            let result = unsafe {
                libc::syscall(
                    libc::SYS_move_pages,
                    0usize,
                    count,
                    pointers.as_ptr(),
                    ptr::null::<i32>(),
                    statuses.as_mut_ptr(),
                    0usize,
                )
            };
            if result < 0 {
                return Err(NUMAError::Inquiry(io::Error::last_os_error()));
            }
            topology.count_pages(&mut sizes, &statuses[..count])?;
        }
        Ok(sizes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_statuses_count_nodes_and_unassigned_pages_separately() {
        let topology = NUMATopology {
            maximum: 2,
            page_size: 4096,
        };
        let mut sizes = [0; 4];
        topology
            .count_pages(&mut sizes, &[2, 0, 2, -libc::ENOENT])
            .unwrap();
        assert_eq!(sizes, [4096, 0, 8192, 4096]);
        for status in [-libc::EFAULT, 3] {
            assert!(matches!(topology.count_pages(&mut sizes, &[status]),
                Err(NUMAError::Node {maximum: 2, status: invalid}) if invalid == status));
        }
    }

    #[test]
    fn a_mapping_counts_both_partial_pages_and_observes_cancellation() {
        // SAFETY: sysconf takes no pointers.
        let page_size = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
        let file = crate::native_file::temporary_mapping_file().unwrap();
        file.set_len((page_size * 2) as u64).unwrap();
        let mapping = SharedFileMapping::new(&file, page_size * 2).unwrap();
        let range = (page_size - 1) as u64..(page_size + 1) as u64;
        let topology = NUMATopology {
            maximum: 0,
            page_size,
        };
        // SAFETY: the file and mapping are private to this test and keep their full extent.
        let cancelled = unsafe {
            mapping.numa_page_bytes(range.clone(), &topology, false, &|| {
                Err(QueryCancelled::USER_REQUEST)
            })
        };
        assert!(matches!(cancelled, Err(NUMAError::Cancelled(_))));
        if let Ok(topology) = NUMATopology::detect() {
            // SAFETY: the same live mapping remains exclusively owned.
            let bytes =
                unsafe { mapping.numa_page_bytes(range, &topology, true, &|| Ok(())) }.unwrap();
            assert_eq!(bytes.len(), topology.maximum as usize + 2);
            assert_eq!(bytes.iter().sum::<u64>(), (page_size * 2) as u64);
        }
    }
}
