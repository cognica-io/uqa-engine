//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Files and directories belonging to a closed benchmark database.

use std::{fs, io, path::Path};

pub fn visit(
    root: &Path,
    mut entry: impl FnMut(&Path, &fs::DirEntry, fs::FileType) -> io::Result<()>,
) -> io::Result<()> {
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        for child in fs::read_dir(directory)? {
            let child = child?;
            let path = child.path();
            let kind = child.file_type()?;
            if kind.is_dir() {
                directories.push(path.clone());
            } else if !kind.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "unexpected file type in closed database at {}",
                        path.display()
                    ),
                ));
            }
            entry(
                path.strip_prefix(root).expect("descendant of the seed"),
                &child,
                kind,
            )?;
        }
    }
    Ok(())
}

pub fn copy(source: &Path, destination: &Path) -> io::Result<()> {
    let mut permissions = Vec::new();
    visit(source, |relative, entry, kind| {
        let target = destination.join(relative);
        if kind.is_dir() {
            fs::create_dir(&target)?;
            permissions.push((target, entry.metadata()?.permissions()));
        } else {
            fs::copy(entry.path(), target)?;
        }
        Ok(())
    })?;
    for (directory, mode) in permissions.into_iter().rev() {
        fs::set_permissions(directory, mode)?;
    }
    Ok(())
}
