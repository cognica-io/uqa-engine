//! Decode parser-owned trees with a heap stack. A frame owns its parent until
//! one bounded submessage has been decoded. No reference into a growing vector
//! survives a push. Scalar fields, leaf messages and unknown tags use Prost.

use crate::protobuf as pb;
use prost::encoding::{check_wire_type, decode_key, DecodeContext, WireType};
use prost::{decode_length_delimiter, DecodeError, Message};

type Attach = fn(&mut Element, Element);
struct Link {
    detach: fn(&mut Element) -> Element,
    attach: Attach,
}

macro_rules! payload {
    (inline, $value:expr) => {
        $value
    };
    (boxed, $value:expr) => {
        *$value
    };
}

macro_rules! stored {
    (inline, $value:expr) => {
        $value
    };
    (boxed, $value:expr) => {
        Box::new($value)
    };
}

// Repeated fields always append. Singular fields merge, including consecutive
// occurrences of the same oneof alternative. A different alternative replaces it.
macro_rules! detach {
    (repeated, inline, $parent:ident, $field:ident) => {
        Default::default()
    };
    (optional, $storage:ident, $parent:ident, $field:ident) => {
        $parent
            .$field
            .take()
            .map(|item| payload!($storage, item))
            .unwrap_or_default()
    };
    (alternative, $storage:ident, $parent:ident, $field:ident) => {
        match $parent.node.take() {
            Some(pb::node::Node::$field(item)) => payload!($storage, item),
            _ => Default::default(),
        }
    };
}

macro_rules! attach {
    (repeated, $parent:ident, $field:ident, $value:expr) => {
        $parent.$field.push($value)
    };
    (optional, $parent:ident, $field:ident, $value:expr) => {
        $parent.$field = Some($value)
    };
    (alternative, $parent:ident, $field:ident, $value:expr) => {
        $parent.node = Some(pb::node::Node::$field($value))
    };
}

// Keep construction and attachment in separate functions per field. In a
// debug build a single match with hundreds of construction temporaries would
// otherwise reserve stack space for all the alternatives at once.
macro_rules! tree_messages {
    ($($owner:ident { $($tag:literal => $field:ident: $kind:ident $storage:ident $child:ident,)* })*) => {
        enum Element {
            $($owner(pb::$owner),)*
        }

        impl Element {
            fn link(&self, tag: u32) -> Option<Link> {
                match (self, tag) {
                    $($((Self::$owner(_), $tag) => Some(Link {
                        detach: |parent| {
                            let Self::$owner(_value) = parent else { unreachable!() };
                            Self::$child(detach!($kind, $storage, _value, $field))
                        },
                        attach: |parent, child| {
                            let (Self::$owner(value), Self::$child(item)) = (parent, child) else { unreachable!() };
                            attach!($kind, value, $field, stored!($storage, item));
                        },
                    }),)*)*
                    _ => None,
                }
            }

            fn merge_field(&mut self, tag: u32, wire: WireType, input: &mut &[u8]) -> Result<(), DecodeError> {
                match self {
                    $(Self::$owner(value) => value.merge_field(tag, wire, input, DecodeContext::default()),)*
                }
            }
        }
    };
}

include!(concat!(env!("OUT_DIR"), "/tree_links.rs"));

struct Parent<'a> {
    message: Element,
    remaining: &'a [u8],
    attach: Attach,
}

pub(crate) fn decode(mut input: &[u8]) -> Result<pb::ParseResult, DecodeError> {
    let mut parents = Vec::<Parent<'_>>::new();
    let mut current = Element::ParseResult(pb::ParseResult::default());
    loop {
        if input.is_empty() {
            let Some(mut parent) = parents.pop() else {
                let Element::ParseResult(tree) = current else {
                    unreachable!()
                };
                return Ok(tree);
            };
            (parent.attach)(&mut parent.message, current);
            current = parent.message;
            input = parent.remaining;
            continue;
        }
        let (tag, wire) = decode_key(&mut input)?;
        if let Some(link) = current.link(tag) {
            check_wire_type(WireType::LengthDelimited, wire)?;
            let len = decode_length_delimiter(&mut input)?;
            if len > input.len() {
                return Err(DecodeError::new("buffer underflow"));
            }
            let (child, remaining) = input.split_at(len);
            parents
                .try_reserve(1)
                .map_err(|_| DecodeError::new("insufficient memory for parse tree"))?;
            let next = (link.detach)(&mut current);
            parents.push(Parent {
                message: current,
                remaining,
                attach: link.attach,
            });
            current = next;
            input = child;
        } else {
            current.merge_field(tag, wire, &mut input)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native_bytes(sql: &str) -> Vec<u8> {
        let statement = std::ffi::CString::new(sql).unwrap();
        // SAFETY: the input stays alive throughout the call. Copy the bytes
        // before returning the result to the native parser.
        unsafe {
            let result = crate::bindings::pg_query_parse_protobuf_opts(
                statement.as_ptr(),
                crate::ParseMode::Default as i32,
            );
            let bytes = result.error.is_null().then(|| {
                std::slice::from_raw_parts(
                    result.parse_tree.data.cast::<u8>(),
                    result.parse_tree.len,
                )
                .to_vec()
            });
            crate::bindings::pg_query_free_protobuf_parse_result(result);
            bytes.expect("valid SQL")
        }
    }

    #[test]
    fn tree_decoder_preserves_prost_fields_and_rejects_corrupt_frames() {
        for sql in [
            "SELECT 1, 'a', true, NULL, 2.25, B'10', $1; SELECT 2",
            "SELECT CASE WHEN a > 0 THEN (SELECT a) ELSE b END FROM t WHERE x IN (2,3)",
            "SELECT 1 UNION ALL (SELECT 2 INTERSECT SELECT 3)",
            "CREATE TABLE t(i integer DEFAULT 4 CHECK (i>0)); INSERT INTO t(i) VALUES (5), (6) RETURNING i",
        ] {
            let bytes = native_bytes(sql);
            assert_eq!(decode(&bytes).unwrap(), pb::ParseResult::decode(bytes.as_slice()).unwrap());
            for end in 0..bytes.len() {
                let input = &bytes[..end];
                assert_eq!(decode(input).ok(), pb::ParseResult::decode(input).ok());
            }
        }
    }

    #[test]
    fn singular_nodes_merge_matching_alternatives_and_replace_different_ones() {
        // Merge two RawStmt messages in a single repeated-field element.
        // Use the schema's own encoder for both the envelope and the fields.
        let envelope = pb::ParseResult {
            stmts: vec![pb::RawStmt::default()],
            ..Default::default()
        }
        .encode_to_vec();
        let mut header = envelope.as_slice();
        let (tag, wire) = decode_key(&mut header).unwrap();
        for second in ["SELECT 2", "DELETE FROM t", "SELECT 3 UNION SELECT 4"] {
            let mut entry = Vec::new();
            for sql in ["SELECT 1", second] {
                let tree = pb::ParseResult::decode(native_bytes(sql).as_slice()).unwrap();
                tree.stmts[0].encode(&mut entry).unwrap();
            }
            let mut bytes = Vec::new();
            prost::encoding::encode_key(tag, wire, &mut bytes);
            prost::encode_length_delimiter(entry.len(), &mut bytes).unwrap();
            bytes.extend(entry);
            assert_eq!(
                decode(&bytes).unwrap(),
                pb::ParseResult::decode(bytes.as_slice()).unwrap()
            );
        }
    }

    #[test]
    fn direct_recursive_statement_edges_do_not_consume_the_calls_stack() {
        let depth = 256;
        let sql = format!("SELECT 1{}", " UNION ALL SELECT 2".repeat(depth));
        let result = crate::parse(&sql).unwrap();
        let Some(pb::node::Node::SelectStmt(select)) =
            &result.protobuf.stmts[0].stmt.as_ref().unwrap().node
        else {
            panic!("expected a select statement");
        };
        assert_eq!(
            std::iter::successors(Some(select.as_ref()), |node| node.larg.as_deref()).count(),
            depth + 1
        );
    }
}
