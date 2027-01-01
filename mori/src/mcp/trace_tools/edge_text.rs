//! What the trace reads from paths and from the JSON text of a CALLS edge.

use std::ffi::CStr;

fn find(text: &[u8], part: &[u8]) -> Option<usize> {
    text.windows(part.len()).position(|window| window == part)
}

/// Whether a path looks like a test file. A path relative to the project root
/// has no slash before its first directory.
pub(super) fn is_test_file(path: &CStr) -> bool {
    let path = path.to_bytes();
    ["/test", "test_", "_test.", "/spec/", ".test."]
        .iter()
        .any(|part| find(path, part.as_bytes()).is_some())
        || ["tests/", "test/", "spec/", "__tests__/"]
            .iter()
            .any(|dir| path.starts_with(dir.as_bytes()))
}

/// The public class of a resolver strategy. The indexer has about 20 strategy
/// names and gains more with each language, so a reply names the class and a
/// renamed strategy does not change it. Only an empty strategy has no class.
pub(super) fn strategy_class(strategy: &[u8]) -> Option<&'static CStr> {
    Some(match strategy {
        b"" => return None,
        b"lsp_unresolved" | b"unknown" => c"unresolved",
        _ if strategy.starts_with(b"lsp_") => c"lsp",
        _ if strategy.starts_with(b"php_") || strategy.starts_with(b"perl_") => {
            c"language_rule"
        }
        _ => c"heuristic",
    })
}

#[derive(Debug, PartialEq)]
pub(super) struct Evidence {
    pub(super) class: &'static CStr,
    /// `None` when the edge records no confidence, unlike a recorded 0.
    pub(super) confidence: Option<f64>,
}

/// How the edge was resolved. `None` when it records no strategy, as most
/// edges other than CALLS do.
pub(super) fn evidence(properties: &CStr) -> Option<Evidence> {
    const KEY: &[u8] = b"\"strategy\"";
    let text = properties.to_bytes();
    let mut quoted = text[find(text, KEY)? + KEY.len()..].split(|&b| b == b'"');
    quoted.next();
    let strategy = quoted.next()?;
    // A string needs its closing quote.
    quoted.next()?;
    Some(Evidence {
        class: strategy_class(strategy)?,
        confidence: confidence(properties).filter(|value| *value >= 0.0),
    })
}

fn confidence(properties: &CStr) -> Option<f64> {
    let text = properties.to_bytes_with_nul();
    let key = find(text, b"\"confidence\"")?;
    let colon = key + text[key..].iter().position(|&b| b == b':')?;
    let number = text[colon + 1..].as_ptr().cast();
    let mut end = std::ptr::null_mut();
    // SAFETY: The rest of the text ends with its NUL.
    let value = unsafe { libc::strtod(number, &mut end) };
    (end.cast_const() != number).then_some(value)
}

/// The serialized argument array of a call, up to its closing bracket.
pub(super) fn arguments(properties: &CStr) -> Option<&[u8]> {
    let text = properties.to_bytes();
    let text = &text[find(text, b"\"args\"")?..];
    let text = &text[text.iter().position(|&b| b == b'[')?..];
    let mut depth = 0_usize;
    for (index, byte) in text.iter().enumerate() {
        match byte {
            b'[' => depth += 1,
            b']' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(&text[..=index]);
        }
    }
    Some(text)
}

/// Whether a call can run an override of its declared target, because it goes
/// through an instance (`self.m`, `obj.m`, `$this.m`). A bare call, a `::`
/// path, a type or a constructed object (`Cls.m`, `Factory().m`, `new X().m`)
/// and a super or base call run the declared target. Unknown callee text
/// counts as dispatching, because the list says "possible".
pub(super) fn dispatches(callee: &[u8]) -> bool {
    if callee.is_empty() {
        return true;
    }
    let mut depth = 0_usize;
    let dot = callee.iter().position(|byte| {
        match byte {
            b'(' | b'[' | b'<' => depth += 1,
            b')' | b']' | b'>' => depth = depth.saturating_sub(1),
            _ => {}
        }
        *byte == b'.' && depth == 0
    });
    let Some(dot) = dot else {
        return false;
    };
    let start = callee.iter().take_while(|&&byte| byte == b'$').count();
    let root = &callee[start..];
    let receiver = root
        .split(|byte| matches!(byte, b'.' | b'(' | b'[' | b'<'))
        .next()
        .unwrap_or_default();
    !(find(&callee[..dot], b"::").is_some()
        || root.starts_with(b"new ")
        || matches!(receiver, b"super" | b"base")
        || root.first().is_some_and(u8::is_ascii_uppercase))
}

/// Whether the text of a call that does not `dispatches` leaves open whether it
/// runs an override: a bare `step()`, `b->step()` or `LOOP.halt()`. A super or
/// base call, a `::` path and a new object run the declared target.
pub(super) fn is_unclear(callee: &[u8]) -> bool {
    !callee.starts_with(b"new ")
        && find(callee, b"::").is_none()
        && !callee
            .split(|byte| matches!(byte, b'.' | b'(' | b'-'))
            .any(|part| matches!(part, b"super" | b"base"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paths_match_nested_and_root_relative_directories() {
        for path in [
            c"tests/a.c",
            c"spec/a.rb",
            c"src/tests/a.c",
            c"a/test_b.py",
            c"a/b_test.go",
            c"a/b.test.ts",
            c"__tests__/a.js",
        ] {
            assert!(is_test_file(path), "{path:?}");
        }
        for path in [c"", c"src/contest.c", c"src/spec.rb", c"src/a.ts"] {
            assert!(!is_test_file(path), "{path:?}");
        }
    }

    #[test]
    fn evidence_keeps_a_recorded_zero_apart_from_none() {
        let read = |text| evidence(text).map(|e| (e.class, e.confidence));
        assert_eq!(
            read(c"{\"strategy\":\"lsp_x\",\"confidence\":0}"),
            Some((c"lsp", Some(0.0)))
        );
        for text in [
            c"{\"strategy\":\"lsp_x\"}",
            c"{\"strategy\":\"lsp_x\",\"confidence\":null}",
            c"{\"strategy\":\"lsp_x\",\"confidence\":-1}",
            c"{\"strategy\":\"lsp_x\",\"confidence\"",
        ] {
            assert_eq!(read(text), Some((c"lsp", None)), "{text:?}");
        }
        for text in [
            c"",
            c"{}",
            c"{\"strategy\":\"\"}",
            c"{\"strategy\":\"lsp_x",
            c"{\"strategy\":5}",
        ] {
            assert_eq!(read(text), None, "{text:?}");
        }
    }

    #[test]
    fn arguments_end_at_the_matching_bracket() {
        assert_eq!(
            arguments(c"{\"args\":[1,[2]],\"x\":[3]}"),
            Some(b"[1,[2]]".as_slice())
        );
        assert_eq!(arguments(c"{\"args\":[1,[2]"), Some(b"[1,[2]".as_slice()));
        assert_eq!(arguments(c"{\"args\":5}"), None);
        assert_eq!(arguments(c"{}"), None);
    }

    #[test]
    fn only_calls_through_an_instance_dispatch() {
        for callee in ["", "self.m", "$this.m", "a[0].m", "f(a.b).m", "a.B::m"] {
            assert!(dispatches(callee.as_bytes()), "{callee}");
        }
        for callee in [
            "m",
            "g(a.b)",
            "Cls.m",
            "$Cls.m",
            "ns::a.m",
            "new x().m",
            "super.m",
            "base.m",
            "super().m",
        ] {
            assert!(!dispatches(callee.as_bytes()), "{callee}");
        }
    }
}
