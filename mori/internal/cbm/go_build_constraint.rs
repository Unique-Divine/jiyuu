//! Tell whether the build of a Go package can contain a file, by the build
//! constraint at its top.

/// The values that an expression can have. The platform is open, so a tag such
/// as `linux` can be true or false. A tag that only a flag sets is false.
#[derive(Clone, Copy)]
struct Values {
    yes: bool,
    no: bool,
}

const PLATFORM: &[&[u8]] = &[
    b"aix",
    b"android",
    b"darwin",
    b"dragonfly",
    b"freebsd",
    b"illumos",
    b"ios",
    b"js",
    b"linux",
    b"netbsd",
    b"openbsd",
    b"plan9",
    b"solaris",
    b"wasip1",
    b"windows",
    b"unix",
    b"386",
    b"amd64",
    b"arm",
    b"arm64",
    b"loong64",
    b"mips",
    b"mips64",
    b"mips64le",
    b"mipsle",
    b"ppc64",
    b"ppc64le",
    b"riscv64",
    b"s390x",
    b"wasm",
    b"cgo",
    b"gc",
    b"gccgo",
    b"race",
    b"msan",
    b"asan",
];

fn tag(name: &[u8]) -> Values {
    let open = PLATFORM.contains(&name)
        || name.starts_with(b"go1.")
        || name.starts_with(b"goexperiment.");
    Values {
        yes: open,
        no: true,
    }
}

fn not(a: Values) -> Values {
    Values {
        yes: a.no,
        no: a.yes,
    }
}

fn and(a: Values, b: Values) -> Values {
    Values {
        yes: a.yes && b.yes,
        no: a.no || b.no,
    }
}

fn or(a: Values, b: Values) -> Values {
    not(and(not(a), not(b)))
}

struct Expression<'a>(&'a [u8]);

impl<'a> Expression<'a> {
    fn take(&mut self, token: &[u8]) -> bool {
        self.0 = self.0.trim_ascii_start();
        let rest = self.0.strip_prefix(token);
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    fn any(&mut self) -> Option<Values> {
        let mut value = self.all()?;
        while self.take(b"||") {
            value = or(value, self.all()?);
        }
        Some(value)
    }

    fn all(&mut self) -> Option<Values> {
        let mut value = self.term()?;
        while self.take(b"&&") {
            value = and(value, self.term()?);
        }
        Some(value)
    }

    fn term(&mut self) -> Option<Values> {
        // Each `!` or `(` reads a byte of one line, and the line is bounded.
        if self.take(b"!") {
            return self.term().map(not);
        }
        if self.take(b"(") {
            let value = self.any()?;
            return self.take(b")").then_some(value);
        }
        let len = self
            .0
            .iter()
            .position(|b| !b.is_ascii_alphanumeric() && !b"_.".contains(b))
            .unwrap_or(self.0.len());
        let (name, rest) = self.0.split_at(len);
        self.0 = rest;
        (len > 0).then(|| tag(name))
    }
}

/// `// +build a,b !c`: a comma is "and", a space is "or".
fn old_line(line: &[u8]) -> Values {
    let terms = line
        .split(u8::is_ascii_whitespace)
        .filter(|option| !option.is_empty())
        .map(|option| {
            option
                .split(|&b| b == b',')
                .map(|term| match term.strip_prefix(b"!") {
                    Some(name) => not(tag(name)),
                    None => tag(term),
                })
                .fold(
                    Values {
                        yes: true,
                        no: false,
                    },
                    and,
                )
        });
    terms.fold(
        Values {
            yes: false,
            no: true,
        },
        or,
    )
}

/// The text of each `//` comment that is not inside a `/* */` comment.
fn line_comments(head: &[u8]) -> Vec<&[u8]> {
    const LONGEST: usize = 1024;
    let mut inside = false;
    let mut comments = Vec::new();
    for line in head.split(|&b| b == b'\n') {
        let mut rest = line.trim_ascii();
        loop {
            if inside {
                let Some(end) = rest.windows(2).position(|w| w == b"*/") else {
                    break;
                };
                rest = rest[end + 2..].trim_ascii_start();
                inside = false;
            } else if let Some(text) = rest.strip_prefix(b"//") {
                if text.len() <= LONGEST {
                    comments.push(text);
                }
                break;
            } else if let Some(text) = rest.strip_prefix(b"/*") {
                rest = text;
                inside = true;
            } else {
                break;
            }
        }
    }
    comments
}

/// The part before the last blank line. An old constraint stands there.
fn before_blank_line(head: &[u8]) -> &[u8] {
    let (mut start, mut end) = (0, 0);
    for line in head.split_inclusive(|&b| b == b'\n') {
        if line.ends_with(b"\n") && line.trim_ascii().is_empty() {
            end = start;
        }
        start += line.len();
    }
    &head[..end]
}

/// Can a build without tags of its own contain the file? `head` is the source
/// before the `package` line. A line that Go cannot read leaves no file out.
pub(crate) fn can_build(head: &[u8]) -> bool {
    let after = |line: &'_ [u8], word: &[u8]| {
        line.strip_prefix(word).is_some_and(|rest| {
            rest.first().is_some_and(u8::is_ascii_whitespace)
        })
    };
    let comments = line_comments(head);
    if let Some(line) = comments.iter().find(|line| after(line, b"go:build")) {
        let mut expression = Expression(&line[b"go:build".len()..]);
        return expression.any().is_none_or(|value| value.yes);
    }
    line_comments(before_blank_line(head))
        .into_iter()
        .map(<[u8]>::trim_ascii_start)
        .filter(|line| after(line, b"+build"))
        .all(|line| old_line(&line[b"+build".len()..]).yes)
}

#[cfg(test)]
mod tests {
    use super::can_build;

    #[test]
    fn a_tag_that_only_a_flag_sets_leaves_the_file_out() {
        for (head, expected) in [
            ("", true),
            ("// Package shop sells.\n", true),
            ("//go:build ignore\n\n", false),
            ("// Copyright\n\n//go:build tools\r\n\n", false),
            ("//go:build linux\n\n", true),
            ("//go:build !linux\n\n", true),
            ("//go:build !ignore\n\n", true),
            ("//go:build linux && ignore\n\n", false),
            ("//go:build (linux && !cgo) || integration\n\n", true),
            ("//go:build !(windows || ignore)\n\n", true),
            ("//go:build go1.21\n\n", true),
            ("//go:build linux &&\n\n", true),
            ("//go:builder ignore\n\n", true),
            ("// +build ignore\n\n", false),
            ("// +build linux,ignore darwin\n\n", true),
            ("// +build linux\n// +build tools\n\n", false),
            ("//go:build linux\n// +build ignore\n\n", true),
            ("/* text\n//go:build ignore\n*/\n\n", true),
            ("/* text */\n//go:build ignore\n", false),
            ("/* a */ /* b\n*/\n// +build ignore\r\n\r\n", false),
            ("// +build ignore\n", true),
            ("// +build ignore\n\n// Package shop sells.\n", false),
        ] {
            assert_eq!(can_build(head.as_bytes()), expected, "{head:?}");
        }
    }
}
