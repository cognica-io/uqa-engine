//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{DeepLearnOutput, DeepModel, DocId, Engine, LearnOptions, SQLError, TrainingSet};
use std::sync::Arc;

const VECTOR_CALIBRATION_MODEL_PREFIX: &str = "vector_calibration_model::";

fn vector_calibration_model_key(name: &str) -> Result<String, SQLError> {
    if name.trim().is_empty() {
        return Err(SQLError::TypeMismatch(
            "vector calibration model name must not be empty".into(),
        ));
    }
    Ok(format!("{VECTOR_CALIBRATION_MODEL_PREFIX}{name}"))
}

impl Engine {
    pub fn save_model(&self, name: &str, model: &DeepModel) -> Result<(), SQLError> {
        self.with_implicit_transaction(|engine| engine.save_model_inner(name, model))
    }

    fn save_model_inner(&self, name: &str, model: &DeepModel) -> Result<(), SQLError> {
        let json = serde_json::to_string(model)
            .map_err(|e| SQLError::Internal(format!("model serialise: {e}")))?;
        let mut models = self.durable.models.write();
        if let Some(catalog) = self.storage.catalog.as_ref() {
            catalog
                .save_model(name, &json)
                .map_err(|e| SQLError::Internal(format!("catalog save_model: {e}")))?;
        }
        models.insert(name.to_string(), Arc::new(model.clone()))?;
        drop(models);
        self.note_catalog_registry_changed();
        Ok(())
    }

    pub fn load_model(&self, name: &str) -> Result<Option<DeepModel>, SQLError> {
        self.with_direct_read_snapshot(|engine| engine.load_model_in_execution(name))
    }

    pub(crate) fn load_model_in_execution(
        &self,
        name: &str,
    ) -> Result<Option<DeepModel>, SQLError> {
        let Some(catalog) = self.storage.catalog.as_ref() else {
            return Ok(self
                .durable
                .models
                .read()
                .get(name)
                .map(|model| (**model).clone()));
        };
        let json = catalog
            .load_model(name)
            .map_err(|err| SQLError::Internal(format!("catalog load_model: {err}")))?;
        let model = json
            .as_deref()
            .map(serde_json::from_str::<DeepModel>)
            .transpose()
            .map_err(|err| SQLError::Internal(format!("catalog model decode: {err}")))?;
        let mut cache = self.durable.models.write();
        match model.as_ref() {
            Some(model) => {
                cache.insert(name.to_string(), Arc::new(model.clone()))?;
            }
            None => {
                cache.remove(name)?;
            }
        }
        Ok(model)
    }

    pub fn drop_model(&self, name: &str) -> Result<bool, SQLError> {
        self.with_implicit_transaction(|engine| engine.drop_model_inner(name))
    }

    fn drop_model_inner(&self, name: &str) -> Result<bool, SQLError> {
        if self.load_model_in_execution(name)?.is_none() {
            return Ok(false);
        }
        let mut models = self.durable.models.write();
        if let Some(catalog) = self.storage.catalog.as_ref() {
            catalog
                .drop_model(name)
                .map_err(|err| SQLError::Internal(format!("catalog drop_model: {err}")))?;
        }
        models.remove(name)?;
        drop(models);
        self.note_catalog_registry_changed();
        Ok(true)
    }

    /// compatibility alias for [`Engine::drop_model`].
    pub fn delete_model(&self, name: &str) -> Result<bool, SQLError> {
        self.drop_model(name)
    }

    /// Train an analytical deep model and persist it under `name`.
    pub fn deep_learn(
        &self,
        name: &str,
        training_set: &TrainingSet,
        options: &LearnOptions,
    ) -> Result<DeepLearnOutput, SQLError> {
        self.model_training_context()
            .train(name, training_set, options)
    }

    /// Parse a JSON [`TrainingSet`], train it, and persist the model.
    pub fn deep_learn_json(
        &self,
        name: &str,
        training_json: &str,
        options: &LearnOptions,
    ) -> Result<DeepLearnOutput, SQLError> {
        self.model_training_context()
            .train_json(name, training_json, options)
    }

    /// Train from a table containing `features` and `label` columns.
    pub fn deep_learn_table(
        &self,
        name: &str,
        table: &str,
        options: &LearnOptions,
    ) -> Result<DeepLearnOutput, SQLError> {
        // Reading the training rows materializes virtual generated columns, which evaluates SQL expressions under the session's statement context.
        let _statement_thread = self.statement_thread_context().enter();
        self.model_training_context()
            .train_table(name, table, options)
    }

    /// Persist Bayesian calibration parameters for a named signal. The
    /// Parameters arrive serialized as JSON so callers can persist arbitrary
    /// `(alpha, beta, base_rate, ...)` shapes without a fixed struct.
    pub fn save_scoring_params(&self, name: &str, params_json: &str) -> Result<(), SQLError> {
        self.with_implicit_transaction(|engine| {
            let warning = engine.lexical_key_warning(name, params_json)?;
            engine.save_scoring_params_inner(name, params_json)?;
            if let Some(warning) = warning {
                engine.push_sql_notice(warning);
            }
            Ok(())
        })
    }

    pub(crate) fn save_scoring_params_inner(
        &self,
        name: &str,
        params_json: &str,
    ) -> Result<(), SQLError> {
        // Physical retrieval workers publish through this adapter without reentering the public mutation scope.
        if self.current_transaction_is_read_only() {
            return Err(SQLError::Routine {
                sqlstate: "25006".into(),
                message: "cannot save scoring parameters in a read-only transaction".into(),
            });
        }
        self.lock_scoring_parameter_write(name)?;
        let mut scoring_params = self.durable.scoring_params.write();
        if let Some(catalog) = self.storage.catalog.as_ref() {
            catalog
                .save_scoring_params(name, params_json)
                .map_err(|e| SQLError::Internal(format!("catalog save_scoring_params: {e}")))?;
        }
        scoring_params.insert(name.to_string(), params_json.to_string())?;
        drop(scoring_params);
        self.note_catalog_registry_changed();
        Ok(())
    }

    fn read_scoring_parameters<T>(
        &self,
        from_generation: impl FnOnce(&uqa_storage::catalog::scoring_params::ScoringParameters) -> T,
        from_catalog: impl FnOnce(&dyn uqa_storage::CatalogFacade) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        if let Some(snapshot) = &self.query_catalog_snapshot {
            return Ok(from_generation(&snapshot.scoring_params));
        }
        match self.storage.catalog.as_deref() {
            Some(catalog) => from_catalog(catalog),
            None => Ok(from_generation(&self.durable.scoring_params.read())),
        }
    }

    /// Load parameters for a signal from the statement's visible catalog.
    pub fn load_scoring_params(&self, name: &str) -> Result<Option<String>, SQLError> {
        self.read_scoring_parameters(
            |parameters| parameters.get(name).cloned(),
            |catalog| {
                let value = catalog.load_scoring_params(name).map_err(|err| {
                    SQLError::Internal(format!("catalog load_scoring_params: {err}"))
                })?;
                let mut cache = self.durable.scoring_params.write();
                match value.as_ref() {
                    Some(json) => cache.insert(name.to_string(), json.clone())?,
                    None => {
                        cache.remove(name)?;
                    }
                }
                Ok(value)
            },
        )
    }

    /// Read the same statement-visible parameters as [`Self::load_scoring_params`].
    pub fn try_load_scoring_params(&self, name: &str) -> Result<Option<String>, SQLError> {
        self.load_scoring_params(name)
    }

    /// Snapshot every persisted `(name, params_json)` pair.
    pub fn load_all_scoring_params(&self) -> Result<Vec<(String, String)>, SQLError> {
        self.read_scoring_parameters(
            |parameters| {
                parameters
                    .iter()
                    .map(|(name, json)| (name.clone(), json.clone()))
                    .collect()
            },
            |catalog| {
                let mut rows = catalog.load_all_scoring_params().map_err(|err| {
                    SQLError::Internal(format!("catalog load_all_scoring_params: {err}"))
                })?;
                self.durable
                    .scoring_params
                    .write()
                    .replace(rows.iter().cloned())?;
                rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                Ok(rows)
            },
        )
    }

    /// Drop persisted scoring parameters for a single signal. Returns
    /// `true` when something was removed.
    pub fn drop_scoring_params(&self, name: &str) -> Result<bool, SQLError> {
        self.with_implicit_transaction(|engine| engine.drop_scoring_params_inner(name))
    }

    /// Persist a typed vector-calibration model, including the corpus, index,
    /// embedding-model, candidate-K, and version provenance that constrains
    /// its safe reuse.
    pub fn save_vector_calibration_model(
        &self,
        name: &str,
        model: &uqa_scoring::VectorCalibrationModel,
    ) -> Result<(), SQLError> {
        let key = vector_calibration_model_key(name)?;
        let json = model
            .to_json()
            .map_err(|error| SQLError::TypeMismatch(error.to_string()))?;
        self.save_scoring_params(&key, &json)
    }

    /// Load and validate a persisted vector-calibration model. Unsupported
    /// schema versions and invalid numeric parameters are errors rather than
    /// silently falling back to query-pool calibration.
    pub fn load_vector_calibration_model(
        &self,
        name: &str,
    ) -> Result<Option<uqa_scoring::VectorCalibrationModel>, SQLError> {
        let key = vector_calibration_model_key(name)?;
        self.load_scoring_params(&key)?
            .as_deref()
            .map(uqa_scoring::VectorCalibrationModel::from_json)
            .transpose()
            .map_err(|error| SQLError::TypeMismatch(error.to_string()))
    }

    pub fn drop_vector_calibration_model(&self, name: &str) -> Result<bool, SQLError> {
        let key = vector_calibration_model_key(name)?;
        self.drop_scoring_params(&key)
    }

    fn drop_scoring_params_inner(&self, name: &str) -> Result<bool, SQLError> {
        self.lock_scoring_parameter_write(name)?;
        if self.load_scoring_params(name)?.is_none() {
            return Ok(false);
        }
        let mut scoring_params = self.durable.scoring_params.write();
        if let Some(catalog) = self.storage.catalog.as_ref() {
            catalog
                .drop_scoring_params(name)
                .map_err(|err| SQLError::Internal(format!("catalog drop_scoring_params: {err}")))?;
        }
        scoring_params.remove(name)?;
        drop(scoring_params);
        self.note_catalog_registry_changed();
        Ok(true)
    }

    /// Run saved-model inference through the shared operator optimizer and
    /// plan executor. A missing model retains the public API's `None`
    /// contract; the physical driver only receives known models.
    pub fn deep_predict(&self, name: &str) -> Result<Option<Vec<(DocId, f64)>>, SQLError> {
        self.with_direct_read_snapshot(|engine| {
            if engine.load_model_in_execution(name)?.is_none() {
                return Ok(None);
            }
            let tree = uqa_operators::OperatorTree::DeepPredict {
                model: name.to_string(),
            };
            let entries =
                crate::operator_tree_bridge::execute_scored_tree(engine, "", "", &[], &tree)?;
            Ok(Some(
                entries
                    .into_iter()
                    .map(|entry| (entry.doc_id, entry.score))
                    .collect(),
            ))
        })
    }

    pub fn deep_predict_features(
        &self,
        name: &str,
        examples: &[(DocId, Vec<f64>)],
    ) -> Result<Vec<(DocId, f64)>, SQLError> {
        self.with_direct_read_snapshot(|engine| {
            let model = engine
                .load_model_in_execution(name)?
                .ok_or_else(|| SQLError::Unsupported(format!("unknown model {name:?}")))?;
            let (scores, _) = model
                .predict_features(examples)
                .map_err(|e| SQLError::Unsupported(format!("deep_predict: {e}")))?;
            Ok(scores)
        })
    }
}
