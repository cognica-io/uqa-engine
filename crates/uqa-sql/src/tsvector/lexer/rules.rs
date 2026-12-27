//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered transitions for the default text search parser in `PostgreSQL` 18.4.
//! Derived from `src/backend/tsearch/wparser_def.c`. Portions Copyright (c)
//! 1996-2025, `PostgreSQL` Global Development Group. See the `PostgreSQL`
//! notice packaged with the SQL crate for provenance and license.

use super::{Branch, Rule, Token};

use super::Action::{
    Advance, Emit, Go, HostAndPath, Merge, Parts, ReadAgain, Restart, Revert, TagNameEnd, Try,
};
use super::Predicate::{
    ASCIILetter, Alphanumeric, Any, Continuation, Digit, End, Hex, HostAhead, Ignored, Is, Letter,
    NonWord, OnlyHost, PathAhead, URLCharacter, Whitespace,
};

// Declare each parser state together with its ordered alternatives.
macro_rules! states {
    ($initial:ident => $first:expr, $($state:ident => $choices:expr),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub(super) enum State {
            #[default]
            $initial,
            $($state,)+
        }

        impl State {
            pub(super) fn rules(self) -> &'static [Rule] {
                use State::{$initial, $($state),+};
                match self {
                    $initial => $first,
                    $($state => $choices,)+
                }
            }
        }
    };
}

states! {
    Base => &[
        (End, Advance, Branch::Keep),
        (Is('<'), Try(TagFirst), Branch::Keep),
        (Ignored, Go(Space), Branch::Keep),
        (ASCIILetter, Go(ASCIIWord), Branch::Keep),
        (Letter, Go(Word), Branch::Keep),
        (Digit, Go(UnsignedInt), Branch::Keep),
        (Is('-'), Try(SignedIntFirst), Branch::Keep),
        (Is('+'), Try(SignedIntFirst), Branch::Keep),
        (Is('&'), Try(XMLEntityFirst), Branch::Keep),
        (Is('~'), Try(FileTwiddle), Branch::Keep),
        (Is('/'), Try(FileFirst), Branch::Keep),
        (Is('.'), Try(PathFirstFirst), Branch::Keep),
        (Any, Go(Space), Branch::Keep),
    ],
    NumWord => &[
        (End, Emit(Token::Alphanumeric, Base), Branch::Keep),
        (Alphanumeric, Advance, Branch::Keep),
        (Continuation, Advance, Branch::Keep),
        (Is('@'), Try(Email), Branch::Keep),
        (Is('/'), Try(FileFirst), Branch::Keep),
        (Is('.'), Try(FileNext), Branch::Keep),
        (Is('-'), Try(HyphenNumWordFirst), Branch::Keep),
        (Any, Emit(Token::Alphanumeric, Base), Branch::Keep),
    ],
    ASCIIWord => &[
        (End, Emit(Token::ASCIIWord, Base), Branch::Keep),
        (ASCIILetter, Advance, Branch::Keep),
        (Is('.'), Try(HostFirstDomain), Branch::Keep),
        (Is('.'), Try(FileNext), Branch::Keep),
        (Is('-'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('-'), Try(HyphenASCIIWordFirst), Branch::Keep),
        (Is('_'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('@'), Try(Email), Branch::Keep),
        (Is(':'), Try(ProtocolFirst), Branch::Keep),
        (Is('/'), Try(FileFirst), Branch::Keep),
        (Digit, Try(Host), Branch::Keep),
        (Digit, Go(NumWord), Branch::Keep),
        (Letter, Go(Word), Branch::Keep),
        (Continuation, Go(Word), Branch::Keep),
        (Any, Emit(Token::ASCIIWord, Base), Branch::Keep),
    ],
    Word => &[
        (End, Emit(Token::Word, Base), Branch::Keep),
        (Letter, Advance, Branch::Keep),
        (Continuation, Advance, Branch::Keep),
        (Digit, Go(NumWord), Branch::Keep),
        (Is('-'), Try(HyphenWordFirst), Branch::Keep),
        (Any, Emit(Token::Word, Base), Branch::Keep),
    ],
    UnsignedInt => &[
        (End, Emit(Token::UnsignedInteger, Base), Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Is('.'), Try(HostFirstDomain), Branch::Keep),
        (Is('.'), Try(UnsignedDecimalFirst), Branch::Keep),
        (Is('e'), Try(MantissaFirst), Branch::Keep),
        (Is('E'), Try(MantissaFirst), Branch::Keep),
        (Is('-'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('_'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('@'), Try(Email), Branch::Keep),
        (ASCIILetter, Try(Host), Branch::Keep),
        (Letter, Go(NumWord), Branch::Keep),
        (Continuation, Go(NumWord), Branch::Keep),
        (Is('/'), Try(FileFirst), Branch::Keep),
        (Any, Emit(Token::UnsignedInteger, Base), Branch::Keep),
    ],
    SignedIntFirst => &[
        (End, Revert, Branch::Keep),
        (Digit, Go(SignedInt), Branch::Discard),
        (Any, Revert, Branch::Keep),
    ],
    SignedInt => &[
        (End, Emit(Token::SignedInteger, Base), Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Is('.'), Try(DecimalFirst), Branch::Keep),
        (Is('e'), Try(MantissaFirst), Branch::Keep),
        (Is('E'), Try(MantissaFirst), Branch::Keep),
        (Any, Emit(Token::SignedInteger, Base), Branch::Keep),
    ],
    Space => &[
        (End, Emit(Token::Blank, Base), Branch::Keep),
        (Is('<'), Emit(Token::Blank, Base), Branch::Keep),
        (Ignored, Advance, Branch::Keep),
        (Is('-'), Emit(Token::Blank, Base), Branch::Keep),
        (Is('+'), Emit(Token::Blank, Base), Branch::Keep),
        (Is('&'), Emit(Token::Blank, Base), Branch::Keep),
        (Is('/'), Emit(Token::Blank, Base), Branch::Keep),
        (NonWord, Advance, Branch::Keep),
        (Any, Emit(Token::Blank, Base), Branch::Keep),
    ],
    UnsignedDecimalFirst => &[
        (End, Revert, Branch::Keep),
        (Digit, Go(UnsignedDecimal), Branch::Discard),
        (Any, Revert, Branch::Keep),
    ],
    UnsignedDecimal => &[
        (End, Emit(Token::Decimal, Base), Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Is('.'), Try(VersionFirst), Branch::Keep),
        (Is('e'), Try(MantissaFirst), Branch::Keep),
        (Is('E'), Try(MantissaFirst), Branch::Keep),
        (Any, Emit(Token::Decimal, Base), Branch::Keep),
    ],
    DecimalFirst => &[
        (End, Revert, Branch::Keep),
        (Digit, Go(Decimal), Branch::Discard),
        (Any, Revert, Branch::Keep),
    ],
    Decimal => &[
        (End, Emit(Token::Decimal, Base), Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Is('.'), Try(UnsignedVersion), Branch::Keep),
        (Is('e'), Try(MantissaFirst), Branch::Keep),
        (Is('E'), Try(MantissaFirst), Branch::Keep),
        (Any, Emit(Token::Decimal, Base), Branch::Keep),
    ],
    UnsignedVersion => &[
        (End, Revert, Branch::Keep),
        (Digit, Restart(SignedVersion), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    SignedVersion => &[
        (End, Revert, Branch::Keep),
        (Digit, Emit(Token::Blank, UnsignedInt), Branch::Finish),
        (Any, Advance, Branch::Keep),
    ],
    VersionFirst => &[
        (End, Revert, Branch::Keep),
        (Digit, Go(Version), Branch::Discard),
        (Any, Revert, Branch::Keep),
    ],
    Version => &[
        (End, Emit(Token::Version, Base), Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Is('.'), Try(VersionFirst), Branch::Keep),
        (Any, Emit(Token::Version, Base), Branch::Keep),
    ],
    MantissaFirst => &[
        (End, Revert, Branch::Keep),
        (Digit, Go(Mantissa), Branch::Discard),
        (Is('+'), Go(MantissaSign), Branch::Keep),
        (Is('-'), Go(MantissaSign), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    MantissaSign => &[
        (End, Revert, Branch::Keep),
        (Digit, Go(Mantissa), Branch::Discard),
        (Any, Revert, Branch::Keep),
    ],
    Mantissa => &[
        (End, Emit(Token::Scientific, Base), Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Any, Emit(Token::Scientific, Base), Branch::Keep),
    ],
    XMLEntityFirst => &[
        (End, Revert, Branch::Keep),
        (Is('#'), Go(XMLEntityNumFirst), Branch::Keep),
        (ASCIILetter, Go(XMLEntity), Branch::Keep),
        (Is(':'), Go(XMLEntity), Branch::Keep),
        (Is('_'), Go(XMLEntity), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    XMLEntity => &[
        (End, Revert, Branch::Keep),
        (Alphanumeric, Advance, Branch::Keep),
        (Is(':'), Advance, Branch::Keep),
        (Is('_'), Advance, Branch::Keep),
        (Is('.'), Advance, Branch::Keep),
        (Is('-'), Advance, Branch::Keep),
        (Is(';'), Go(XMLEntityEnd), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    XMLEntityNumFirst => &[
        (End, Revert, Branch::Keep),
        (Is('x'), Go(XMLEntityHexNumFirst), Branch::Keep),
        (Is('X'), Go(XMLEntityHexNumFirst), Branch::Keep),
        (Digit, Go(XMLEntityNum), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    XMLEntityHexNumFirst => &[
        (End, Revert, Branch::Keep),
        (Hex, Go(XMLEntityHexNum), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    XMLEntityNum => &[
        (End, Revert, Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Is(';'), Go(XMLEntityEnd), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    XMLEntityHexNum => &[
        (End, Revert, Branch::Keep),
        (Hex, Advance, Branch::Keep),
        (Is(';'), Go(XMLEntityEnd), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    XMLEntityEnd => &[(Any, Emit(Token::Entity, Base), Branch::Discard)],
    TagFirst => &[
        (End, Revert, Branch::Keep),
        (Is('/'), Try(TagCloseFirst), Branch::Keep),
        (Is('!'), Try(CommentFirst), Branch::Keep),
        (Is('?'), Try(XMLBegin), Branch::Keep),
        (ASCIILetter, Try(TagName), Branch::Keep),
        (Is(':'), Try(TagName), Branch::Keep),
        (Is('_'), Try(TagName), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    XMLBegin => &[
        (End, Revert, Branch::Keep),
        (Is('x'), Go(Tag), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    TagCloseFirst => &[
        (End, Revert, Branch::Keep),
        (ASCIILetter, Go(TagName), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    TagName => &[
        (End, Revert, Branch::Keep),
        (Is('/'), Go(TagBeginEnd), Branch::Keep),
        (Is('>'), TagNameEnd(TagEnd), Branch::Keep),
        (Whitespace, TagNameEnd(Tag), Branch::Keep),
        (Alphanumeric, Advance, Branch::Keep),
        (Is(':'), Advance, Branch::Keep),
        (Is('_'), Advance, Branch::Keep),
        (Is('.'), Advance, Branch::Keep),
        (Is('-'), Advance, Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    TagBeginEnd => &[
        (End, Revert, Branch::Keep),
        (Is('>'), Go(TagEnd), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    Tag => &[
        (End, Revert, Branch::Keep),
        (Is('>'), TagNameEnd(TagEnd), Branch::Keep),
        (Is('\''), Go(SingleQuotedTag), Branch::Keep),
        (Is('"'), Go(QuotedTag), Branch::Keep),
        (ASCIILetter, Advance, Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Is('='), Advance, Branch::Keep),
        (Is('-'), Advance, Branch::Keep),
        (Is('_'), Advance, Branch::Keep),
        (Is('#'), Advance, Branch::Keep),
        (Is('/'), Advance, Branch::Keep),
        (Is(':'), Advance, Branch::Keep),
        (Is('.'), Advance, Branch::Keep),
        (Is('&'), Advance, Branch::Keep),
        (Is('?'), Advance, Branch::Keep),
        (Is('%'), Advance, Branch::Keep),
        (Is('~'), Advance, Branch::Keep),
        (Whitespace, TagNameEnd(Tag), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    SingleQuotedTag => &[
        (End, Revert, Branch::Keep),
        (Is('\\'), Try(TagEscape), Branch::Keep),
        (Is('\''), Go(Tag), Branch::Keep),
        (Any, Advance, Branch::Keep),
    ],
    QuotedTag => &[
        (End, Revert, Branch::Keep),
        (Is('\\'), Try(TagEscape), Branch::Keep),
        (Is('"'), Go(Tag), Branch::Keep),
        (Any, Advance, Branch::Keep),
    ],
    TagEscape => &[(End, Revert, Branch::Keep), (Any, Merge, Branch::Keep)],
    TagEnd => &[(Any, Emit(Token::Tag, Base), Branch::Finish)],
    CommentFirst => &[
        (End, Revert, Branch::Keep),
        (Is('-'), Go(CommentLast), Branch::Keep),
        (Is('D'), Go(Tag), Branch::Keep),
        (Is('d'), Go(Tag), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    CommentLast => &[
        (End, Revert, Branch::Keep),
        (Is('-'), Go(Comment), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    Comment => &[
        (End, Revert, Branch::Keep),
        (Is('-'), Go(CloseCommentFirst), Branch::Keep),
        (Any, Advance, Branch::Keep),
    ],
    CloseCommentFirst => &[
        (End, Revert, Branch::Keep),
        (Is('-'), Go(CloseCommentLast), Branch::Keep),
        (Any, Go(Comment), Branch::Keep),
    ],
    CloseCommentLast => &[
        (End, Revert, Branch::Keep),
        (Is('-'), Advance, Branch::Keep),
        (Is('>'), Go(CommentEnd), Branch::Keep),
        (Any, Go(Comment), Branch::Keep),
    ],
    CommentEnd => &[(Any, Emit(Token::Tag, Base), Branch::Finish)],
    HostFirstDomain => &[
        (End, Revert, Branch::Keep),
        (ASCIILetter, Go(HostDomainSecond), Branch::Keep),
        (Digit, Go(Host), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    HostDomainSecond => &[
        (End, Revert, Branch::Keep),
        (ASCIILetter, Go(HostDomain), Branch::Keep),
        (Digit, Try(Host), Branch::Keep),
        (Is('-'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('_'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('.'), Try(HostFirstDomain), Branch::Keep),
        (Is('@'), Try(Email), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    HostDomain => &[
        (End, Emit(Token::Host, Base), Branch::Finish),
        (ASCIILetter, Advance, Branch::Keep),
        (Digit, Try(Host), Branch::Keep),
        (Is(':'), Try(PortFirst), Branch::Keep),
        (Is('-'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('_'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('.'), Try(HostFirstDomain), Branch::Keep),
        (Is('@'), Try(Email), Branch::Keep),
        (Digit, Revert, Branch::Keep),
        (OnlyHost, Emit(Token::Host, URLPathStart), Branch::Finish),
        (Is('/'), Try(FullURL), Branch::Keep),
        (Any, Emit(Token::Host, Base), Branch::Finish),
    ],
    PortFirst => &[
        (End, Revert, Branch::Keep),
        (Digit, Go(Port), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    Port => &[
        (End, Emit(Token::Host, Base), Branch::Finish),
        (Digit, Advance, Branch::Keep),
        (OnlyHost, Emit(Token::Host, URLPathStart), Branch::Finish),
        (Is('/'), Try(FullURL), Branch::Keep),
        (Any, Emit(Token::Host, Base), Branch::Finish),
    ],
    HostFirstAlphanumeric => &[
        (End, Revert, Branch::Keep),
        (Digit, Go(Host), Branch::Keep),
        (ASCIILetter, Go(Host), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    Host => &[
        (End, Revert, Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (ASCIILetter, Advance, Branch::Keep),
        (Is('@'), Try(Email), Branch::Keep),
        (Is('.'), Try(HostFirstDomain), Branch::Keep),
        (Is('-'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Is('_'), Try(HostFirstAlphanumeric), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    Email => &[
        (OnlyHost, Revert, Branch::Keep),
        (HostAhead, Emit(Token::Email, Base), Branch::Finish),
        (Any, Revert, Branch::Keep),
    ],
    FileFirst => &[
        (End, Revert, Branch::Keep),
        (ASCIILetter, Go(File), Branch::Keep),
        (Digit, Go(File), Branch::Keep),
        (Is('.'), Go(PathFirst), Branch::Keep),
        (Is('_'), Go(File), Branch::Keep),
        (Is('~'), Try(FileTwiddle), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    FileTwiddle => &[
        (End, Revert, Branch::Keep),
        (ASCIILetter, Go(File), Branch::Keep),
        (Digit, Go(File), Branch::Keep),
        (Is('_'), Go(File), Branch::Keep),
        (Is('/'), Go(FileFirst), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    PathFirst => &[
        (End, Revert, Branch::Keep),
        (ASCIILetter, Go(File), Branch::Keep),
        (Digit, Go(File), Branch::Keep),
        (Is('_'), Go(File), Branch::Keep),
        (Is('.'), Go(PathSecond), Branch::Keep),
        (Is('/'), Go(FileFirst), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    PathFirstFirst => &[
        (End, Revert, Branch::Keep),
        (Is('.'), Go(PathSecond), Branch::Keep),
        (Is('/'), Go(FileFirst), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    PathSecond => &[
        (End, Emit(Token::File, Base), Branch::Discard),
        (Is('/'), Try(FileFirst), Branch::Keep),
        (Is('/'), Emit(Token::File, Base), Branch::Discard),
        (Whitespace, Emit(Token::File, Base), Branch::Discard),
        (Any, Revert, Branch::Keep),
    ],
    File => &[
        (End, Emit(Token::File, Base), Branch::Keep),
        (ASCIILetter, Advance, Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Is('.'), Try(FileNext), Branch::Keep),
        (Is('_'), Advance, Branch::Keep),
        (Is('-'), Advance, Branch::Keep),
        (Is('/'), Try(FileFirst), Branch::Keep),
        (Any, Emit(Token::File, Base), Branch::Keep),
    ],
    FileNext => &[
        (End, Revert, Branch::Keep),
        (ASCIILetter, Go(File), Branch::Discard),
        (Digit, Go(File), Branch::Discard),
        (Is('_'), Go(File), Branch::Discard),
        (Any, Revert, Branch::Keep),
    ],
    URLPathFirst => &[
        (End, Revert, Branch::Keep),
        (URLCharacter, Go(URLPath), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    URLPathStart => &[(Any, Go(URLPath), Branch::Keep)],
    URLPath => &[
        (End, Emit(Token::URLPath, Base), Branch::Keep),
        (URLCharacter, Advance, Branch::Keep),
        (Any, Emit(Token::URLPath, Base), Branch::Keep),
    ],
    FullURL => &[
        (End, Revert, Branch::Keep),
        (PathAhead, HostAndPath(Token::URL, Base), Branch::Finish),
        (Any, Revert, Branch::Keep),
    ],
    ProtocolFirst => &[
        (End, Revert, Branch::Keep),
        (Is('/'), Go(ProtocolSecond), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    ProtocolSecond => &[
        (End, Revert, Branch::Keep),
        (Is('/'), Go(ProtocolEnd), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    ProtocolEnd => &[(Any, Emit(Token::Protocol, Base), Branch::Finish)],
    HyphenASCIIWordFirst => &[
        (End, Revert, Branch::Keep),
        (ASCIILetter, Go(HyphenASCIIWord), Branch::Keep),
        (Letter, Go(HyphenWord), Branch::Keep),
        (Digit, Go(HyphenDigitLookahead), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    HyphenASCIIWord => &[
        (
            End,
            Parts(Token::ASCIIHyphenated, ParseHyphen),
            Branch::Finish,
        ),
        (ASCIILetter, Advance, Branch::Keep),
        (Letter, Go(HyphenWord), Branch::Keep),
        (Continuation, Go(HyphenWord), Branch::Keep),
        (Digit, Go(HyphenNumWord), Branch::Keep),
        (Is('-'), Try(HyphenASCIIWordFirst), Branch::Keep),
        (
            Any,
            Parts(Token::ASCIIHyphenated, ParseHyphen),
            Branch::Finish,
        ),
    ],
    HyphenWordFirst => &[
        (End, Revert, Branch::Keep),
        (Letter, Go(HyphenWord), Branch::Keep),
        (Digit, Go(HyphenDigitLookahead), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    HyphenWord => &[
        (End, Parts(Token::Hyphenated, ParseHyphen), Branch::Finish),
        (Letter, Advance, Branch::Keep),
        (Continuation, Advance, Branch::Keep),
        (Digit, Go(HyphenNumWord), Branch::Keep),
        (Is('-'), Try(HyphenWordFirst), Branch::Keep),
        (Any, Parts(Token::Hyphenated, ParseHyphen), Branch::Finish),
    ],
    HyphenNumWordFirst => &[
        (End, Revert, Branch::Keep),
        (Letter, Go(HyphenNumWord), Branch::Keep),
        (Digit, Go(HyphenDigitLookahead), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    HyphenNumWord => &[
        (
            End,
            Parts(Token::AlphanumericHyphenated, ParseHyphen),
            Branch::Finish,
        ),
        (Alphanumeric, Advance, Branch::Keep),
        (Continuation, Advance, Branch::Keep),
        (Is('-'), Try(HyphenNumWordFirst), Branch::Keep),
        (
            Any,
            Parts(Token::AlphanumericHyphenated, ParseHyphen),
            Branch::Finish,
        ),
    ],
    HyphenDigitLookahead => &[
        (End, Revert, Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Letter, Go(HyphenNumWord), Branch::Keep),
        (Continuation, Go(HyphenNumWord), Branch::Keep),
        (Any, Revert, Branch::Keep),
    ],
    ParseHyphen => &[
        (End, ReadAgain(Base), Branch::Keep),
        (ASCIILetter, Go(HyphenASCIIWordPart), Branch::Keep),
        (Letter, Go(HyphenWordPart), Branch::Keep),
        (Digit, Try(HyphenUnsignedInt), Branch::Keep),
        (Is('-'), Try(ParseHyphenHyphen), Branch::Keep),
        (Any, ReadAgain(Base), Branch::Keep),
    ],
    ParseHyphenHyphen => &[
        (End, Revert, Branch::Keep),
        (
            Alphanumeric,
            Emit(Token::Blank, ParseHyphen),
            Branch::Discard,
        ),
        (
            Continuation,
            Emit(Token::Blank, ParseHyphen),
            Branch::Discard,
        ),
        (Any, Revert, Branch::Keep),
    ],
    HyphenWordPart => &[
        (End, Emit(Token::HyphenatedPart, Base), Branch::Keep),
        (Letter, Advance, Branch::Keep),
        (Continuation, Advance, Branch::Keep),
        (Digit, Go(HyphenNumWordPart), Branch::Keep),
        (Any, Emit(Token::HyphenatedPart, ParseHyphen), Branch::Keep),
    ],
    HyphenASCIIWordPart => &[
        (End, Emit(Token::HyphenatedASCIIPart, Base), Branch::Keep),
        (ASCIILetter, Advance, Branch::Keep),
        (Letter, Go(HyphenWordPart), Branch::Keep),
        (Continuation, Go(HyphenWordPart), Branch::Keep),
        (Digit, Go(HyphenNumWordPart), Branch::Keep),
        (
            Any,
            Emit(Token::HyphenatedASCIIPart, ParseHyphen),
            Branch::Keep,
        ),
    ],
    HyphenNumWordPart => &[
        (
            End,
            Emit(Token::HyphenatedAlphanumericPart, Base),
            Branch::Keep,
        ),
        (Alphanumeric, Advance, Branch::Keep),
        (Continuation, Advance, Branch::Keep),
        (
            Any,
            Emit(Token::HyphenatedAlphanumericPart, ParseHyphen),
            Branch::Keep,
        ),
    ],
    HyphenUnsignedInt => &[
        (End, Revert, Branch::Keep),
        (Digit, Advance, Branch::Keep),
        (Letter, Go(HyphenNumWordPart), Branch::Discard),
        (Continuation, Go(HyphenNumWordPart), Branch::Discard),
        (Any, Revert, Branch::Keep),
    ],
}

pub(super) fn spacing_continuation(c: char) -> bool {
    matches!(u32::from(c),0x0903 | 0x093e..=0x0940 | 0x0949..=0x094c | 0x0982..=0x0983 | 0x09be..=0x09c0 | 0x09c7..=0x09c8 | 0x09cb..=0x09cc | 0x09d7 | 0x0a03 | 0x0a3e..=0x0a40 | 0x0a83 | 0x0abe..=0x0ac0 | 0x0ac9 | 0x0acb..=0x0acc | 0x0b02..=0x0b03 | 0x0b3e | 0x0b40 | 0x0b47..=0x0b48 | 0x0b4b..=0x0b4c | 0x0b57 | 0x0bbe..=0x0bbf | 0x0bc1..=0x0bc2 | 0x0bc6..=0x0bc8 | 0x0bca..=0x0bcc | 0x0bd7 | 0x0c01..=0x0c03 | 0x0c41..=0x0c44 | 0x0c82..=0x0c83 | 0x0cbe | 0x0cc0..=0x0cc4 | 0x0cc7..=0x0cc8 | 0x0cca..=0x0ccb | 0x0cd5..=0x0cd6 | 0x0d02..=0x0d03 | 0x0d3e..=0x0d40 | 0x0d46..=0x0d48 | 0x0d4a..=0x0d4c | 0x0d57 | 0x0d82..=0x0d83 | 0x0dcf..=0x0dd1 | 0x0dd8..=0x0ddf | 0x0df2..=0x0df3 | 0x0f3e..=0x0f3f | 0x0f7f | 0x102b..=0x102c | 0x1031 | 0x1038 | 0x103b..=0x103c | 0x1056..=0x1057 | 0x1062..=0x1064 | 0x1067..=0x106d | 0x1083..=0x1084 | 0x1087..=0x108c | 0x108f | 0x17b6 | 0x17be..=0x17c5 | 0x17c7..=0x17c8 | 0x1923..=0x1926 | 0x1929..=0x192b | 0x1930..=0x1931 | 0x1933..=0x1938 | 0x19b0..=0x19c0 | 0x19c8..=0x19c9 | 0x1a19..=0x1a1b | 0x1b04 | 0x1b35 | 0x1b3b | 0x1b3d..=0x1b41 | 0x1b43..=0x1b44 | 0x1b82 | 0x1ba1 | 0x1ba6..=0x1ba7 | 0x1baa | 0x1c24..=0x1c2b | 0x1c34..=0x1c35 | 0xa823..=0xa824 | 0xa827 | 0xa880..=0xa881 | 0xa8b4..=0xa8c3 | 0xa952..=0xa953 | 0xaa2f..=0xaa30 | 0xaa33..=0xaa34 | 0xaa4d)
}
