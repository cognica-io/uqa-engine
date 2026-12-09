//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::copy::{compile_copy, decode_copy_input};
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn read_source(
    input: &mut impl Read,
    cancellation: &CancellationToken,
) -> Result<Vec<String>, SQLError> {
    let options = compile_copy("COPY t FROM STDIN")?.options;
    let columns = ["n".to_string()];
    let memory = MemoryBudget::new(64 << 10);
    let mut decoder = CopyDecoder::new(
        input,
        &options,
        &columns,
        ProductionControl::new(&memory, cancellation, cancellation),
    )?;
    let mut values = Vec::new();
    while let Some(row) = decoder.read_row()? {
        values.push(row[0].clone().unwrap());
    }
    Ok(values)
}

#[test]
fn copy_input_checks_cancellation_before_read_and_after_data_or_eof() {
    struct Source {
        token: CancellationToken,
        reads: usize,
        count: usize,
    }
    impl Read for Source {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            buffer[0] = b'1';
            self.token.cancel();
            Ok(self.count)
        }
    }
    for count in [0, 1] {
        let token = CancellationToken::new();
        let mut input = Source {
            token: token.clone(),
            reads: 0,
            count,
        };
        assert_eq!(
            read_source(&mut input, &token).unwrap_err().sqlstate(),
            Some("57014")
        );
        assert_eq!(input.reads, 1);
        assert_eq!(
            read_source(&mut input, &token).unwrap_err().sqlstate(),
            Some("57014")
        );
        assert_eq!(input.reads, 1);
    }
}

#[test]
fn copy_input_preserves_partial_reads_interruption_and_source_errors() {
    struct Source {
        reads: usize,
        fail: bool,
    }
    impl Read for Source {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            match self.reads {
                1 => Err(std::io::ErrorKind::Interrupted.into()),
                2 => {
                    buffer[..2].copy_from_slice(b"1\n");
                    Ok(2)
                }
                _ if self.fail => Err(std::io::Error::other("original source failure")),
                _ => Ok(0),
            }
        }
    }
    let token = CancellationToken::new();
    assert_eq!(
        read_source(
            &mut Source {
                reads: 0,
                fail: false
            },
            &token
        )
        .unwrap(),
        vec!["1".to_string()]
    );
    let error = read_source(
        &mut Source {
            reads: 0,
            fail: true,
        },
        &token,
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("58030"));
    assert!(error.to_string().contains("original source failure"));
}

struct Fragments<'a> {
    data: &'a [u8],
    width: usize,
}

impl Read for Fragments<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = buffer.len().min(self.width);
        self.data.read(&mut buffer[..count])
    }
}

#[test]
fn short_reads_preserve_postgresql_text_and_csv_records() {
    let columns = ["a".to_string(), "b".to_string()];
    let cases: &[(&str, &[u8], &[[&str; 2]])] = &[
        (
            "",
            b"one\ttwo\rthree\tfour\r",
            &[["one", "two"], ["three", "four"]],
        ),
        (
            "",
            b"one\ttwo\r\nthree\tfour\r\n",
            &[["one", "two"], ["three", "four"]],
        ),
        ("", b"one\\\ncontinued\ttwo\n", &[["one\ncontinued", "two"]]),
        ("", b"one\ttwo\\", &[["one", "two"]]),
        ("", "a雪\tbé\n".as_bytes(), &[["a雪", "bé"]]),
        ("", b"one\ttwo\n\\.\nthree\tfour\n", &[["one", "two"]]),
        (
            "CSV",
            b"\"a\r\nb\",\"c\"\"d\"\r\ne,f\r\n",
            &[["a\r\nb", "c\"d"], ["e", "f"]],
        ),
        ("CSV", b"a\"b,c\"d,e\n", &[["ab,cd", "e"]]),
        ("CSV", b"\"a\"b\",c\",d\n", &[["ab,c", "d"]]),
        (
            "WITH (FORMAT csv, ESCAPE '!')",
            b"\"a!\"b!!\",\"cd\"\n",
            &[["a\"b!", "cd"]],
        ),
    ];
    for &(format, data, expected) in cases {
        let options = compile_copy(&format!("COPY t FROM STDIN {format}"))
            .unwrap()
            .options;
        for width in 1..=data.len() {
            let input = Fragments { data, width };
            let mut decoder =
                CopyDecoder::new(input, &options, &columns, ProductionControl::uncontrolled())
                    .unwrap();
            for pair in expected {
                let values = decoder.read_row().unwrap().unwrap();
                assert_eq!(
                    [values[0].as_deref(), values[1].as_deref()],
                    pair.map(Some),
                    "{format} {data:?} at {width}"
                );
            }
            assert!(decoder.read_row().unwrap().is_none());
        }
    }
}

#[test]
fn copy_marker_line_endings_and_header_errors_match_postgresql() {
    let columns = ["a".to_string(), "b".to_string()];
    for (format, data, message) in [
        (
            "",
            &b"one\ttwo\nthree\tfour\r\n"[..],
            "literal carriage return found in data",
        ),
        (
            "",
            b"one\\\r\ncontinued\ttwo\r\n",
            "missing data for column \"b\"",
        ),
        (
            "",
            b"hi\\.\n",
            "end-of-copy marker is not alone on its line",
        ),
        (
            "",
            b"a\tb\r\n\\.\n",
            "end-of-copy marker does not match previous newline style",
        ),
        ("CSV", b"a,b\n\\.\nc,d\n", "missing data for column \"b\""),
        (
            "CSV",
            b"a,b\n\"unterminated",
            "unterminated CSV quoted field",
        ),
        (
            "WITH (HEADER MATCH)",
            b"a\tx\n",
            "column name mismatch in header line field 2: got \"x\", expected \"b\"",
        ),
        (
            "WITH (HEADER MATCH)",
            b"a\t\\N\n",
            "got null value (\"\\N\"), expected \"b\"",
        ),
    ] {
        let options = compile_copy(&format!("COPY t FROM STDIN {format}"))
            .unwrap()
            .options;
        let error = decode_copy_input(data, &options, &columns).unwrap_err();
        assert_eq!(error.sqlstate(), Some("22P04"));
        assert!(error.to_string().contains(message), "{error}");
    }
    let csv = compile_copy("COPY t FROM STDIN CSV").unwrap().options;
    assert_eq!(
        decode_copy_input(b"\\.\n", &csv, &columns[..1]).unwrap(),
        vec![vec![Some("\\.".to_string())]]
    );
}

#[test]
fn copy_returns_complete_rows_before_requesting_more_input() {
    struct CompleteRow(bool);
    impl Read for CompleteRow {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return Err(std::io::Error::other("second read"));
            }
            buffer[..2].copy_from_slice(b"1\n");
            Ok(2)
        }
    }
    let options = compile_copy("COPY t FROM STDIN").unwrap().options;
    let columns = ["a".to_string()];
    let mut decoder = CopyDecoder::new(
        CompleteRow(false),
        &options,
        &columns,
        ProductionControl::uncontrolled(),
    )
    .unwrap();
    assert_eq!(
        decoder.read_row().unwrap().unwrap(),
        vec![Some("1".to_string())]
    );
    assert_eq!(decoder.read_row().unwrap_err().sqlstate(), Some("58030"));
}
