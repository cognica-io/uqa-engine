//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The sealed registry owns Python objects for the lifetime of every
//! dependent session. No callback or Python address enters the catalog.
use super::{runtime_error, PyRuntimeError};
use pyo3::{prelude::*, types::PyBytes};
use uqa_engine::{
    extensions::{
        bridge, ExtensionRegistry, ExtensionRegistryBuilder, ExtensionValue, PACKAGE_PROTOCOL,
    },
    DatabaseStartup,
};

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add("PACKAGE_PROTOCOL", PACKAGE_PROTOCOL)?;
    module.add_class::<PyExtensionRegistry>()?;
    module.add_class::<PyExtensionValue>()
}

pub(super) fn admit() -> PyResult<()> {
    if bridge::in_callback() {
        return Err(PyRuntimeError::new_err(
            "an extension callback cannot enter the engine",
        ));
    }
    Ok(())
}

pub(super) fn startup(registry: Option<&PyExtensionRegistry>) -> PyResult<DatabaseStartup> {
    admit()?;
    let settings = DatabaseStartup::default();
    Ok(match registry {
        Some(registry) => settings.with_extensions(registry.inner.clone()),
        None => settings,
    })
}

struct Dispatcher {
    interpreter: Py<PyModule>,
    callable: Py<PyAny>,
}

impl bridge::ExtensionHost for Dispatcher {
    fn dispatch(
        &self,
        request: String,
        maximum: usize,
        _control: uqa_core::memory::ProductionControl<'_>,
    ) -> Result<String, String> {
        Python::try_attach(|py| {
            bridge::callback(|| {
                let current = py.import("sys").map_err(|error| error.to_string())?;
                if !current.is(self.interpreter.bind(py)) {
                    return Err("extension belongs to a different Python interpreter".into());
                }
                let response = self
                    .callable
                    .call1(py, (request, maximum))
                    .and_then(|reply| reply.extract::<String>(py))
                    .map_err(|error| error.to_string())?;
                if response.len() > maximum {
                    return Err("extension reply exceeds available memory".into());
                }
                Ok(response)
            })
        })
        .ok_or_else(|| "extension interpreter is unavailable".to_owned())?
    }
}

#[pyclass(name = "ExtensionRegistry", module = "uqa._uqa", frozen)]
pub(super) struct PyExtensionRegistry {
    inner: ExtensionRegistry,
}
#[pymethods]
impl PyExtensionRegistry {
    #[new]
    fn new(py: Python<'_>, packages: Vec<Py<PyAny>>) -> PyResult<Self> {
        admit()?;
        let mut builder = ExtensionRegistryBuilder::default();
        for package in packages {
            let (registration, artifact, callable): (String, Vec<u8>, Py<PyAny>) =
                package.bind(py).call_method0("_deployment")?.extract()?;
            if !callable.bind(py).is_callable() {
                return Err(pyo3::exceptions::PyTypeError::new_err(
                    "expected a package dispatcher",
                ));
            }
            let host = Dispatcher {
                interpreter: py.import("sys")?.unbind(),
                callable,
            };
            builder = builder
                .register_host(&registration, &artifact, host)
                .map_err(runtime_error)?;
        }
        Ok(Self {
            inner: builder.seal().map_err(runtime_error)?,
        })
    }
}

/// A retained value returned by SQL. Only a validated frame can create it.
#[pyclass(name = "ExtensionValue", module = "uqa._uqa", frozen)]
pub(super) struct PyExtensionValue(pub(super) ExtensionValue);

#[pymethods]
impl PyExtensionValue {
    #[getter]
    fn database<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.0.identity().ty.database().as_bytes())
    }
    #[getter]
    fn object_id<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.0.identity().ty.object())
    }
    #[getter]
    fn format(&self) -> u32 {
        self.0.identity().format.get()
    }
    #[getter]
    fn payload<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.0.payload())
    }
}
