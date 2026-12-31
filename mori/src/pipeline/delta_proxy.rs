//! The properties a stored node keeps when a repair loads it as a proxy: the
//! few that resolution reads from nodes of unchanged files.

const GENERATED: &str = "generated";

/// A stored node as the preseed query returns it.
#[derive(Clone, Copy)]
pub(crate) struct Stored<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) qualified_name: &'a [u8],
    /// The properties that the query already picked, as a JSON object.
    pub(crate) picked: Option<&'a [u8]>,
    pub(crate) parent_class: Option<&'a [u8]>,
    /// The mark of a member that no source line declares.
    pub(crate) generated: Option<&'a [u8]>,
    pub(crate) is_test: bool,
}

/// `name` without the project in front.
fn relative<'a>(project: &[u8], name: &'a [u8]) -> &'a [u8] {
    if project.is_empty() {
        return name;
    }
    name.strip_prefix(project)
        .and_then(|rest| rest.strip_prefix(b"."))
        .unwrap_or(name)
}

/// `value` as a JSON string. It comes out of JSON text already, so only the
/// two characters that end or escape a string need care.
fn quoted(value: &[u8]) -> Vec<u8> {
    let mut out = vec![b'"'];
    for &byte in value {
        if matches!(byte, b'"' | b'\\') {
            out.push(b'\\');
        }
        out.push(byte);
    }
    out.push(b'"');
    out
}

/// `object` with one more member at its end.
fn with_member(object: &[u8], key: &str, value: &[u8]) -> Vec<u8> {
    let members = object
        .strip_prefix(b"{")
        .and_then(|rest| rest.strip_suffix(b"}"))
        .unwrap_or_default();
    let comma: &[u8] = if members.is_empty() { b"" } else { b"," };
    let key = format!("\"{key}\":");
    [b"{", members, comma, key.as_bytes(), value, b"}"].concat()
}

/// The proxy's properties, as a JSON object.
pub(crate) fn properties(project: &[u8], node: &Stored<'_>) -> Vec<u8> {
    let picked = node.picked.unwrap_or(b"{}");
    // The owner matters only where the qualified name does not show it, such
    // as a Go method's receiver.
    let owner = node.parent_class.filter(|parent| {
        relative(project, node.qualified_name)
            != [relative(project, parent), node.name].join(&b'.')
    });
    let mut props = match owner {
        None => picked.to_vec(),
        Some(parent) => {
            let owner = with_member(b"{}", "parent_class", &quoted(parent));
            match picked.strip_prefix(b"{") {
                Some(rest) if !rest.is_empty() && rest[0] != b'}' => {
                    [&owner[..owner.len() - 1], b",", rest].concat()
                }
                _ => owner,
            }
        }
    };
    if let Some(mark) = node.generated.filter(|mark| !mark.is_empty()) {
        props = with_member(&props, GENERATED, &quoted(mark));
    }
    if node.is_test {
        props = with_member(&props, "is_test", b"true");
    }
    props
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Stored<'static> = Stored {
        name: b"Reset",
        qualified_name: b"shop.order.Reset",
        picked: None,
        parent_class: None,
        generated: None,
        is_test: false,
    };

    fn props(node: Stored<'_>) -> String {
        String::from_utf8(properties(b"shop", &node)).unwrap()
    }

    #[test]
    fn an_owner_is_kept_only_where_the_name_does_not_show_it() {
        let owned = |parent: &'static str| {
            props(Stored {
                parent_class: Some(parent.as_bytes()),
                ..PLAIN
            })
        };
        assert_eq!(props(PLAIN), "{}");
        assert_eq!(owned("shop.order"), "{}");
        assert_eq!(owned("order"), "{}");
        assert_eq!(
            owned("shop.order.Order"),
            r#"{"parent_class":"shop.order.Order"}"#
        );
        // Only a whole first part is the project.
        assert_eq!(owned("shopping"), r#"{"parent_class":"shopping"}"#);
        assert_eq!(owned(r#"a"\b"#), r#"{"parent_class":"a\"\\b"}"#);
    }

    #[test]
    fn every_reason_adds_its_member_in_a_fixed_order() {
        let all = Stored {
            picked: Some(br#"{"http_client":"axios"}"#),
            parent_class: Some(b"Order"),
            generated: Some(b"accessor"),
            is_test: true,
            ..PLAIN
        };
        let mark = format!(r#""{GENERATED}":"accessor""#);
        assert_eq!(
            props(all),
            format!(
                r#"{{"parent_class":"Order","http_client":"axios",{mark},"is_test":true}}"#
            )
        );
        assert_eq!(
            props(Stored {
                picked: Some(b"{}"),
                generated: None,
                ..all
            }),
            r#"{"parent_class":"Order","is_test":true}"#
        );
        assert_eq!(
            props(Stored {
                generated: Some(b""),
                ..PLAIN
            }),
            "{}"
        );
        assert_eq!(
            props(Stored {
                is_test: true,
                ..PLAIN
            }),
            r#"{"is_test":true}"#
        );
    }
}
