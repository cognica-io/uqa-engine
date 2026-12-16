//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Engine creation, file detection, compression, and session creation.

use super::{
    compression_options, pyfunction, pymethods, runtime_error, Engine, PathBuf, PyEngine,
    PyIOError, PyResult, RetainedValue,
};
use crate::extensions::{startup, PyExtensionRegistry};

#[pymethods]
impl PyEngine {
    #[new]
    #[pyo3(signature = (*, extensions=None))]
    fn new(extensions: Option<&PyExtensionRegistry>) -> PyResult<Self> {
        Ok(Self {
            inner: Some(RetainedValue::new(
                startup(extensions)?.in_memory().map_err(runtime_error)?,
            )),
        })
    }

    #[staticmethod]
    #[pyo3(signature = (path, *, extensions=None))]
    fn open(path: PathBuf, extensions: Option<&PyExtensionRegistry>) -> PyResult<Self> {
        Ok(Self {
            inner: Some(RetainedValue::new(
                startup(extensions)?.open(&path).map_err(runtime_error)?,
            )),
        })
    }

    /// Create an independent SQL session over the same persistent database.
    /// Transaction state, prepared statements, variables, search path, and
    /// cancellation are isolated while durable data remains shared.
    fn new_session(&self) -> PyResult<Self> {
        Ok(Self {
            inner: Some(RetainedValue::new(
                self.inner()?.new_session().map_err(runtime_error)?,
            )),
        })
    }

    #[staticmethod]
    #[pyo3(signature = (path, key, *, extensions=None))]
    fn open_encrypted(
        path: PathBuf,
        key: &str,
        extensions: Option<&PyExtensionRegistry>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: Some(RetainedValue::new(
                startup(extensions)?
                    .open_encrypted(&path, key)
                    .map_err(runtime_error)?,
            )),
        })
    }

    #[staticmethod]
    #[pyo3(signature = (path, key=None, *, extensions=None))]
    fn open_auto(
        path: PathBuf,
        key: Option<&str>,
        extensions: Option<&PyExtensionRegistry>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: Some(RetainedValue::new(
                startup(extensions)?
                    .open_auto(&path, key)
                    .map_err(runtime_error)?,
            )),
        })
    }

    #[staticmethod]
    fn detect_database_file(path: PathBuf) -> PyResult<&'static str> {
        let format = Engine::detect_database_file(&path)
            .map_err(|err| PyIOError::new_err(err.to_string()))?;
        Ok(format.as_str())
    }

    #[staticmethod]
    #[pyo3(signature = (path, codec="zstd", page_size=None, chunk_pages=None, level=None, *, extensions=None))]
    fn open_compressed(
        path: PathBuf,
        codec: &str,
        page_size: Option<u32>,
        chunk_pages: Option<u32>,
        level: Option<i32>,
        extensions: Option<&PyExtensionRegistry>,
    ) -> PyResult<Self> {
        let compression = compression_options(codec, page_size, chunk_pages, level)?;
        Ok(Self {
            inner: Some(RetainedValue::new(
                startup(extensions)?
                    .open_compressed(&path, compression)
                    .map_err(runtime_error)?,
            )),
        })
    }

    #[staticmethod]
    #[pyo3(signature = (path, key, codec="zstd", page_size=None, chunk_pages=None, level=None, *, extensions=None))]
    fn open_compressed_encrypted(
        path: PathBuf,
        key: &str,
        codec: &str,
        page_size: Option<u32>,
        chunk_pages: Option<u32>,
        level: Option<i32>,
        extensions: Option<&PyExtensionRegistry>,
    ) -> PyResult<Self> {
        let compression = compression_options(codec, page_size, chunk_pages, level)?;
        Ok(Self {
            inner: Some(RetainedValue::new(
                startup(extensions)?
                    .open_compressed_encrypted(&path, key, compression)
                    .map_err(runtime_error)?,
            )),
        })
    }
}

#[pyfunction]
#[pyo3(signature = (path, *, extensions=None))]
pub(crate) fn open(path: PathBuf, extensions: Option<&PyExtensionRegistry>) -> PyResult<PyEngine> {
    PyEngine::open(path, extensions)
}

#[pyfunction]
#[pyo3(signature = (path, key, *, extensions=None))]
pub(crate) fn open_encrypted(
    path: PathBuf,
    key: &str,
    extensions: Option<&PyExtensionRegistry>,
) -> PyResult<PyEngine> {
    PyEngine::open_encrypted(path, key, extensions)
}

#[pyfunction]
#[pyo3(signature = (path, key=None, *, extensions=None))]
pub(crate) fn open_auto(
    path: PathBuf,
    key: Option<&str>,
    extensions: Option<&PyExtensionRegistry>,
) -> PyResult<PyEngine> {
    PyEngine::open_auto(path, key, extensions)
}

#[pyfunction]
pub(crate) fn detect_database_file(path: PathBuf) -> PyResult<&'static str> {
    PyEngine::detect_database_file(path)
}

#[pyfunction]
#[pyo3(signature = (path, codec="zstd", page_size=None, chunk_pages=None, level=None, *, extensions=None))]
pub(crate) fn open_compressed(
    path: PathBuf,
    codec: &str,
    page_size: Option<u32>,
    chunk_pages: Option<u32>,
    level: Option<i32>,
    extensions: Option<&PyExtensionRegistry>,
) -> PyResult<PyEngine> {
    PyEngine::open_compressed(path, codec, page_size, chunk_pages, level, extensions)
}

#[pyfunction]
#[pyo3(signature = (path, key, codec="zstd", page_size=None, chunk_pages=None, level=None, *, extensions=None))]
pub(crate) fn open_compressed_encrypted(
    path: PathBuf,
    key: &str,
    codec: &str,
    page_size: Option<u32>,
    chunk_pages: Option<u32>,
    level: Option<i32>,
    extensions: Option<&PyExtensionRegistry>,
) -> PyResult<PyEngine> {
    PyEngine::open_compressed_encrypted(path, key, codec, page_size, chunk_pages, level, extensions)
}
