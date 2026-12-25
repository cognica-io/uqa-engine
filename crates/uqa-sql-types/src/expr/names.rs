//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

pub fn write_relation_component(
    component: &str,
    output: &mut impl std::fmt::Write,
) -> std::fmt::Result {
    let can_render_bare = component
        .bytes()
        .enumerate()
        .all(|(index, byte)| match byte {
            b'a'..=b'z' | b'_' => true,
            b'0'..=b'9' | b'$' => index != 0,
            _ => false,
        });
    if can_render_bare && !component.is_empty() {
        output.write_str(component)
    } else {
        output.write_char('"')?;
        for (index, part) in component.split('"').enumerate() {
            if index != 0 {
                output.write_str("\"\"")?;
            }
            output.write_str(part)?;
        }
        output.write_char('"')
    }
}
