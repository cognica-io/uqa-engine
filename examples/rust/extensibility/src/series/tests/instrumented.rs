//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::{Arc, Mutex};
use uqa_core::CancellationToken;
use uqa_engine::extensions::models::{ModelOptimizer, SectionID};

#[derive(Default, Clone, Debug)]
pub(super) struct ScanTrace {
    pub selected: Vec<SectionID>,
    pub reads: Vec<SectionID>,
}

pub(super) enum Failure {
    Index,
    ExhaustMemory,
    Cancel(CancellationToken),
}

#[derive(Default, Clone)]
pub(super) struct Instrumented {
    pub failure: Arc<Mutex<Option<(usize, Failure)>>>,
    pub scans: Arc<Mutex<ScanTrace>>,
    pub planner: Option<Arc<dyn ModelOptimizer>>,
}
impl Instrumented {
    pub fn trace(&self) -> ScanTrace {
        std::mem::take(&mut *self.scans.lock().unwrap())
    }
    pub fn startup(&self) -> DatabaseStartup {
        configured(
            MODEL,
            manifest(),
            self.clone(),
            include_bytes!("instrumented.rs"),
        )
        .unwrap()
    }
}

struct Traced {
    reads: Arc<Mutex<ScanTrace>>,
    inner: Box<dyn Invocation>,
}
impl Invocation for Traced {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>> {
        let effect = self.inner.resume(response, control)?;
        if let Effect::Read(read) = &effect {
            self.reads.lock().unwrap().reads.push(read.section);
        }
        Ok(effect)
    }
}

impl ModelImplementation for Instrumented {
    fn optimizer(&self) -> Option<&dyn ModelOptimizer> {
        Some(self.planner.as_deref().unwrap_or(&Series))
    }

    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        control: &ModelControl,
    ) -> ModelResult<()> {
        Series.validate_configuration(definition, control)
    }

    fn validate_record(
        &self,
        definition: Definition<'_>,
        section: &Section,
        key: &[u8],
        value: &[u8],
        control: &ModelControl,
    ) -> ModelResult<()> {
        Series.validate_record(definition, section, key, value, control)?;
        if section.id == layout::VALUES {
            let mut scheduled = self.failure.lock().unwrap();
            if let Some((remaining, failure)) = scheduled.as_mut() {
                *remaining -= 1;
                if *remaining == 0 {
                    match failure {
                        Failure::Index => {
                            return Err(ModelError::Invalid("failed secondary index"))
                        }
                        Failure::ExhaustMemory => {
                            let _excess = control.memory().reserve(control.memory().limit())?;
                        }
                        Failure::Cancel(token) => token.cancel(),
                    }
                }
            }
        }
        Ok(())
    }

    fn begin(
        &self,
        call: ModelCall<'_>,
        control: &ModelControl,
    ) -> ModelResult<Box<dyn Invocation>> {
        if let Action::Scan { path, .. } = &call.action {
            self.scans.lock().unwrap().selected.push(path.section);
            return retain(
                Traced {
                    reads: self.scans.clone(),
                    inner: Series.begin(call, control)?,
                },
                control,
            );
        }
        Series.begin(call, control)
    }
}
