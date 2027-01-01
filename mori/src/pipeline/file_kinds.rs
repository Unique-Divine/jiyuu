//! What a file is, by its name or its text: the questions that the passes for
//! infrastructure and GraphQL ask, and the rules in `repair_refusals.rs`.

/// `values.yaml`, or `values-prod.yaml`.
pub(crate) fn is_helm_values(base: &[u8]) -> bool {
    let Some(rest) = base.strip_prefix(b"values") else {
        return false;
    };
    match rest {
        // Only the last extension counts, and there must be a name before it.
        [b'-', name @ ..] => match name.iter().rposition(|&b| b == b'.') {
            Some(dot) if dot > 0 => is_yaml_end(&name[dot..]),
            _ => false,
        },
        _ => is_yaml_end(rest),
    }
}

fn is_yaml_end(end: &[u8]) -> bool {
    end == b".yaml" || end == b".yml"
}

/// The bare name of a kustomization with an extension, in any case.
pub(crate) fn is_kustomization(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"kustomization.yaml")
        || name.eq_ignore_ascii_case(b"kustomization.yml")
}

/// A Kubernetes manifest names its `apiVersion` near the start.
pub(crate) fn is_manifest(name: &[u8], text: &[u8]) -> bool {
    let key = b"apiVersion:";
    !is_kustomization(name)
        && text[..text.len().min(4096)]
            .windows(key.len())
            .any(|part| part.eq_ignore_ascii_case(key))
}

/// A compose file or the config of skaffold.
pub(crate) fn is_build_file(path: &[u8]) -> bool {
    let base = base(path);
    let Some(dot) = path.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    if !is_yaml_end(&path[dot..]) {
        return false;
    }
    let name = base.strip_prefix(b"docker-").unwrap_or(base);
    base.starts_with(b"skaffold")
        || matches!(
            name.strip_prefix(b"compose"),
            Some([b'.' | b'-' | b'_', ..])
        )
}

pub(crate) fn is_gqlgen_config(path: &[u8]) -> bool {
    let base = base(path);
    matches!(
        base.strip_prefix(b".").unwrap_or(base),
        b"gqlgen.yml" | b"gqlgen.yaml"
    )
}

/// Whether a GraphQL text defines schema. Operations alone do not.
pub(crate) fn defines_schema(text: &[u8]) -> bool {
    const KINDS: [&[u8]; 9] = [
        b"type",
        b"interface",
        b"input",
        b"enum",
        b"union",
        b"scalar",
        b"directive",
        b"schema",
        b"extend",
    ];
    let mut depth = 0usize; // braces, brackets and parentheses
    let mut at = 0;
    while let Some(&byte) = text.get(at) {
        match byte {
            b'#' => {
                at += text[at..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .unwrap_or(text.len() - at);
            }
            b'"' => at = after_string(text, at),
            b'{' | b'(' | b'[' => {
                depth += 1;
                at += 1;
            }
            b'}' | b')' | b']' => {
                depth = depth.saturating_sub(1);
                at += 1;
            }
            _ if is_word(byte) || byte == b'$' || byte == b'@' => {
                let start = at;
                at += 1;
                while text.get(at).copied().is_some_and(is_word) {
                    at += 1;
                }
                if depth == 0 && KINDS.contains(&&text[start..at]) {
                    return true;
                }
            }
            _ => at += 1,
        }
    }
    false
}

/// The end of the GraphQL string at `at`, which can be a block.
fn after_string(text: &[u8], mut at: usize) -> usize {
    let quotes = b"\"\"\"";
    let is_block = text[at..].starts_with(quotes);
    at += if is_block { 3 } else { 1 };
    while let Some(&byte) = text.get(at) {
        match byte {
            b'\\' => at += 1,
            b'"' if !is_block => return at + 1,
            b'\n' if !is_block => return at + 1,
            _ if is_block && text[at..].starts_with(quotes) => return at + 3,
            _ => {}
        }
        at += 1;
    }
    text.len()
}

/// Whether a Go text has a method whose receiver ends in `suffix`.
pub(crate) fn has_go_method(text: &[u8], suffix: &[u8]) -> bool {
    let key = b"func";
    (0..text.len()).any(|at| {
        let Some(rest) = text[at..].strip_prefix(key) else {
            return false;
        };
        if at > 0 && is_word(text[at - 1]) {
            return false;
        }
        let open = rest.iter().position(|&b| !is_blank(b));
        let Some(receiver) = open.and_then(|at| rest[at..].strip_prefix(b"("))
        else {
            return false;
        };
        let close = receiver.iter().position(|&b| b == b')' || b == b'\n');
        let Some(close) = close.filter(|&at| receiver[at] == b')') else {
            return false;
        };
        let end = receiver[..close].iter().rposition(|&b| !is_blank(b));
        receiver[..end.map_or(0, |at| at + 1)].ends_with(suffix)
    })
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn base(path: &[u8]) -> &[u8] {
    path.rsplit(|&b| b == b'/').next().unwrap_or(path)
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use crate::delta_rows_ffi::bytes;
    use std::ffi::c_char;

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_helm_values_name(base: *const c_char) -> bool {
        // SAFETY: the text is null or terminated, here and below.
        super::is_helm_values(unsafe { bytes(base) })
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_is_kustomize_file(name: *const c_char) -> bool {
        // SAFETY: as above.
        super::is_kustomization(unsafe { bytes(name) })
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_is_k8s_manifest(
        name: *const c_char,
        text: *const c_char,
    ) -> bool {
        // SAFETY: as above.
        let (known, name, text) =
            unsafe { (!name.is_null(), bytes(name), bytes(text)) };
        known && super::is_manifest(name, text)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_build_path(path: *const c_char) -> bool {
        // SAFETY: as above.
        super::is_build_file(unsafe { bytes(path) })
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_gqlgen_is_config_path(path: *const c_char) -> bool {
        // SAFETY: as above.
        super::is_gqlgen_config(unsafe { bytes(path) })
    }

    /// # Safety
    /// `text` is null or has `len` bytes that outlive the result.
    unsafe fn slice<'a>(text: *const c_char, len: usize) -> &'a [u8] {
        if text.is_null() {
            return b"";
        }
        // SAFETY: the caller upholds it.
        unsafe { std::slice::from_raw_parts(text.cast(), len) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_graphql_text_defines_schema(
        text: *const c_char,
        len: usize,
    ) -> bool {
        // SAFETY: C lends `len` bytes.
        super::defines_schema(unsafe { slice(text, len) })
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_go_text_has_method(
        text: *const c_char,
        len: usize,
        suffix: *const c_char,
    ) -> bool {
        // SAFETY: C lends `len` bytes, and the suffix is null or terminated.
        unsafe { super::has_go_method(slice(text, len), bytes(suffix)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule holds for the first names and not for the others.
    fn check(rule: impl Fn(&[u8]) -> bool, yes: &[&str], no: &[&str]) {
        for name in yes {
            assert!(rule(name.as_bytes()), "{name}");
        }
        for name in no {
            assert!(!rule(name.as_bytes()), "{name}");
        }
    }

    #[test]
    fn names_of_infrastructure_files() {
        check(
            is_helm_values,
            &[
                "values.yaml",
                "values.yml",
                "values-prod.yaml",
                "values-a.b.yml",
            ],
            &[
                "values",
                "values-.yaml",
                "values-prod",
                "values.json",
                "my-values.yaml",
            ],
        );
        check(
            is_kustomization,
            &["kustomization.yaml", "Kustomization.YML"],
            &["kustomization", "kustomization.yaml.bak"],
        );
        check(
            is_build_file,
            &[
                "compose.yaml",
                "a/docker-compose.yml",
                "compose-dev.yaml",
                "docker-compose_ci.yml",
                "skaffold.yaml",
            ],
            &[
                "compose",
                "composer.yaml",
                "compose.json",
                "my-compose.yaml",
            ],
        );
        check(
            is_gqlgen_config,
            &["gqlgen.yml", "a/.gqlgen.yaml"],
            &["gqlgen.json", "..gqlgen.yml", "gqlgen.yml/a"],
        );
    }

    #[test]
    fn a_manifest_names_its_version_near_the_start() {
        let text = b"kind: Pod\napiversion: v1\n";
        assert!(is_manifest(b"pod.yaml", text));
        assert!(!is_manifest(b"kustomization.yaml", text));
        assert!(!is_manifest(b"pod.yaml", b"kind: Pod\n"));
        let late = [&[b' '; 4090][..], text].concat();
        assert!(!is_manifest(b"pod.yaml", &late));
    }

    #[test]
    fn only_definitions_at_the_top_are_schema() {
        check(
            defines_schema,
            &[
                "type A { b: Int }",
                "# query\nextend type A { b: Int }",
                "query { a } enum B { C }",
                "\"\"\"a \" text\"\"\" scalar D",
                "} type A",
            ],
            &[
                "",
                "query { type }",
                "# type A",
                "\"type\"",
                "\"\"\"type A",
                "query A($type: Int) { b }",
                "mytype A",
            ],
        );
    }

    #[test]
    fn a_method_has_a_receiver_with_the_suffix() {
        let has = |text: &str| has_go_method(text.as_bytes(), b"Resolver");
        assert!(has("func (r *queryResolver) A() {}"));
        assert!(has("x\nfunc\t( r *Resolver ) A() {}"));
        assert!(!has("func A(r *Resolver) {}"));
        assert!(!has("func (r *Server) A() {}"));
        assert!(!has("func (r *Resolver\n) A() {}"));
        assert!(!has("myfunc (r *Resolver) A() {}"));
        assert!(has_go_method(b"func (s Server) A() {}", b""));
    }
}
