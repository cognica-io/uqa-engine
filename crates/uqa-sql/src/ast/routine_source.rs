//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

pub use uqa_sql_types::ast::RoutineBodyOrigin;
impl super::CreateFunction {
    /// Transpose a SQL string body's cursor into its defining request, or retain its internal source when no defining request is available. Other body forms retain their existing diagnostic.
    pub fn source_body_error(&self, error: crate::SQLError) -> crate::SQLError {
        match &self.body {
            super::FunctionBody::Source(body)
                if self.language == crate::catalog::languages::RoutineLanguage::SQL =>
            {
                error.in_routine_source(body, self.body_origin.as_ref())
            }
            _ => error,
        }
    }
}
