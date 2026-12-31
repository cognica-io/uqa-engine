//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native XML input validation and declaration-aware result output.

use crate::SQLError;
use uqa_core::memory::{Produced, ProductionControl, ProductionString};

mod declaration;
#[allow(unsafe_code)]
mod parser;

/// SQL/XML input mode selected by the invoking session's `xmloption`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XMLOption {
    Content,
    Document,
}

impl XMLOption {
    pub(crate) const fn explicit(document: bool) -> Self {
        if document {
            Self::Document
        } else {
            Self::Content
        }
    }
}

/// Render the two options retained by the parser for stored XMLPARSE expressions.
pub fn parse_expression_sql<'a, T>(
    arguments: &'a [T],
    document: bool,
    preserve_whitespace: bool,
    render: impl FnOnce(&'a T) -> Result<String, SQLError>,
) -> Result<String, SQLError> {
    let [input] = arguments else {
        return Err(SQLError::Internal("invalid XMLPARSE input".into()));
    };
    let mode = if document { "DOCUMENT" } else { "CONTENT" };
    let space = if preserve_whitespace {
        "PRESERVE"
    } else {
        "STRIP"
    };
    Ok(format!(
        "XMLPARSE({mode} {} {space} WHITESPACE)",
        render(input)?
    ))
}

/// Validate a UTF-8 XML datum without rewriting its stored spelling. Parser contexts own their error and external-resource handlers; no process-global callbacks are replaced.
pub fn validate(input: &str, option: XMLOption) -> Result<(), SQLError> {
    validate_with_notices(input, option, |_| {})
}

/// Validate with the invoking operation's notice sink. Notices are forwarded after the native parser has released its context, including when input ultimately fails.
pub fn validate_with_notices(
    input: &str,
    option: XMLOption,
    notice: impl FnMut(crate::SQLNotice),
) -> Result<(), SQLError> {
    validate_with_control(input, option, &ProductionControl::uncontrolled(), notice)
}

/// Validate while charging native parser allocations and checking both cancellation owners between bounded input reads and allocations.
pub fn validate_with_control(
    input: &str,
    option: XMLOption,
    control: &ProductionControl<'_>,
    notice: impl FnMut(crate::SQLNotice),
) -> Result<(), SQLError> {
    control.check()?;
    let declaration = if option == XMLOption::Content {
        declaration::parse(input, control).map_err(|failure| match failure {
            declaration::Failure::Invalid(detail) => error(option, true, Some(detail.into())),
            declaration::Failure::Control(error) => error.into(),
        })?
    } else {
        declaration::Declaration::default()
    };
    let body = &input[declaration.length..];
    let document = option == XMLOption::Document || declaration::has_doctype(body, control)?;
    parser::process(
        if document { input } else { body },
        document,
        declaration.version.unwrap_or("1.0"),
        None,
        control,
        notice,
    )
    .map(|_| ())
    .map_err(|failure| operation_error(failure, Some(option)))
}

/// Evaluate the `XPath` expression on a document. A scalar is a single item.
pub(crate) fn exists(
    path: &str,
    document: &str,
    control: &ProductionControl<'_>,
    notice: impl FnMut(crate::SQLNotice),
) -> Result<bool, SQLError> {
    control.check()?;
    if path.is_empty() {
        return Err(xpath_error("empty XPath expression", None));
    }
    // Stored XML is UTF-8. Skip its encoding declaration and let the
    // document parser diagnose malformed declarations in the original input.
    let body = match declaration::parse(document, control) {
        Ok(declaration) => &document[declaration.length..],
        Err(declaration::Failure::Invalid(_)) => document,
        Err(declaration::Failure::Control(error)) => return Err(error.into()),
    };
    parser::process(body, true, "", Some(path), control, notice)
        .map_err(|failure| operation_error(failure, None))
}

fn xpath_error(message: &str, detail: Option<String>) -> SQLError {
    diagnostic("10608", message, detail)
}

fn operation_error(failure: parser::Failure, validation: Option<XMLOption>) -> SQLError {
    match failure {
        parser::Failure::Invalid(detail) => match validation {
            Some(option) => error(option, false, detail),
            None => diagnostic("2200M", "could not parse XML document", detail),
        },
        parser::Failure::PathCompile(detail) => xpath_error("invalid XPath expression", detail),
        parser::Failure::PathEval(detail) => xpath_error("could not create XPath object", detail),
        parser::Failure::Memory => SQLError::Routine {
            sqlstate: "53200".into(),
            message: "out of memory while parsing XML".into(),
        },
        parser::Failure::Limit => SQLError::Routine {
            sqlstate: "54000".into(),
            message: "XML input is too large".into(),
        },
        parser::Failure::Control(error) => error.into(),
    }
}

fn error(option: XMLOption, declaration: bool, detail: Option<String>) -> SQLError {
    let (sqlstate, message) = match (option, declaration) {
        (XMLOption::Content, true) => ("2200N", "invalid XML content: invalid XML declaration"),
        (XMLOption::Content, false) => ("2200N", "invalid XML content"),
        (XMLOption::Document, _) => ("2200M", "invalid XML document"),
    };
    diagnostic(sqlstate, message, detail)
}

fn diagnostic(sqlstate: &str, message: &str, detail: Option<String>) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: sqlstate.into(),
        message: message.into(),
        detail,
        hint: None,
    }
}

/// Serialize an admitted XML value for UTF-8 text results. XML-to-text casts retain the stored bytes instead; serialization removes encoding and an unnecessary default declaration.
pub fn output_with_control(
    input: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    control.check()?;
    let declaration = declaration::parse(input, control).map_err(|failure| match failure {
        declaration::Failure::Invalid(detail) => {
            SQLError::Internal(format!("invalid stored XML declaration: {detail}"))
        }
        declaration::Failure::Control(error) => error.into(),
    })?;
    let mut output = ProductionString::new(*control);
    let version = declaration.version.unwrap_or("1.0");
    let mut body = &input[declaration.length..];
    if version != "1.0" || declaration.standalone.is_some() {
        output.push_str("<?xml version=\"")?;
        output.push_str(version)?;
        output.push_str("\"")?;
        if let Some(standalone) = declaration.standalone {
            output.push_str(if standalone {
                " standalone=\"yes\""
            } else {
                " standalone=\"no\""
            })?;
        }
        output.push_str("?>")?;
    } else {
        body = body.strip_prefix('\n').unwrap_or(body);
    }
    output.push_str(body)?;
    Ok(output.finish()?)
}

#[cfg(test)]
mod tests;
