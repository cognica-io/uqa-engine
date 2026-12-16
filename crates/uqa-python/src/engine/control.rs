//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Notices, limits, cancellation, close, and representation.

use super::{
    pymethods, runtime_error, Py, PyAny, PyDict, PyDictMethods, PyEngine, PyResult, PyRuntimeError,
    Python,
};

#[pymethods]
impl PyEngine {
    fn take_sql_notices(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        self.inner()?
            .take_sql_notices()
            .into_iter()
            .map(|notice| {
                let dict = PyDict::new(py);
                dict.set_item("level", notice.level.as_str())?;
                dict.set_item("sqlstate", notice.sqlstate)?;
                dict.set_item("message", notice.message)?;
                dict.set_item("detail", notice.detail)?;
                dict.set_item("hint", notice.hint)?;
                Ok(dict.into_any().unbind())
            })
            .collect()
    }

    fn sql_function_depth_limit(&self) -> PyResult<usize> {
        Ok(self.inner()?.sql_function_depth_limit())
    }

    fn set_sql_function_depth_limit(&self, limit: usize) -> PyResult<()> {
        self.inner()?.set_sql_function_depth_limit(limit);
        Ok(())
    }

    fn cancel(&self) -> PyResult<()> {
        self.inner()?.cancel();
        Ok(())
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        crate::extensions::admit()?;
        let Some(inner) = self.inner.take() else {
            return Ok(());
        };
        // Closing the last session joins maintenance. The worker can be
        // waiting for this interpreter to validate a stored type or model.
        if let Err(error) = py.detach(|| inner.close()) {
            self.inner = Some(inner);
            return Err(PyRuntimeError::new_err(format!("close engine: {error}")));
        }
        Ok(())
    }

    fn __repr__(&self) -> PyResult<String> {
        let Some(inner) = self.inner.as_ref() else {
            return Ok("Engine(closed=True)".to_string());
        };
        Ok(format!(
            "Engine(tables={:?})",
            inner.table_names().map_err(runtime_error)?
        ))
    }
}

impl Drop for PyEngine {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            // Dropping a live handle also closes the last session. When
            // Python is gone, try_attach drops its closure without entering.
            Python::try_attach(move |py| py.detach(move || drop(inner)));
        }
    }
}
