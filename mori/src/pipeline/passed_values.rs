//! Finds the function behind `Toc.insert()` if `Toc` is imported and its
//! functions come from yet another file.
//!
//! The texts are those of `internal/cbm/passed_values.rs`. A name is looked up
//! in a scope: the qualified name of a file, or of its folder for an index
//! file, which is what stands before the names of its symbols.

use std::collections::HashMap;

/// Files that pass a name on from one to the next, and objects in objects.
const DEPTH: usize = 8;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Function,
    Class,
}

#[derive(Default)]
struct Scope {
    passes_on: Vec<u8>,
    /// Local name of an import, and the qualified name of its target.
    imports: Vec<(Vec<u8>, Vec<u8>)>,
}

#[derive(Default)]
pub(crate) struct PassedValues {
    scopes: HashMap<Vec<u8>, Scope>,
    made_of: HashMap<Vec<u8>, Vec<u8>>,
}

enum Value<'t> {
    /// A function or a class.
    Symbol(Vec<u8>, Kind),
    /// A variable: the scope of its file, and what it is made of.
    Made(&'t [u8], &'t [u8]),
    /// `import * as` or `export * as`: all names of a scope.
    All(&'t [u8]),
}

fn join(scope: &[u8], name: &[u8]) -> Vec<u8> {
    [scope, b".", name].concat()
}

fn split(text: &[u8], at: u8) -> Option<(&[u8], &[u8])> {
    let dot = text.iter().position(|&b| b == at)?;
    Some((&text[..dot], &text[dot + 1..]))
}

/// The result if all that were found are the same one.
fn single(mut found: impl Iterator<Item = Vec<u8>>) -> Option<Vec<u8>> {
    let first = found.next()?;
    found.all(|other| other == first).then_some(first)
}

impl PassedValues {
    /// Starts a file again: without imports, and with what it passes on.
    pub(crate) fn file(&mut self, scope: &[u8], passes_on: &[u8]) {
        let scope = self.scopes.entry(scope.to_vec()).or_default();
        scope.passes_on = passes_on.to_vec();
        scope.imports.clear();
    }

    pub(crate) fn import(&mut self, scope: &[u8], local: &[u8], target: &[u8]) {
        self.scopes
            .entry(scope.to_vec())
            .or_default()
            .imports
            .push((local.to_vec(), target.to_vec()));
    }

    pub(crate) fn make(&mut self, variable: &[u8], text: &[u8]) {
        self.made_of.insert(variable.to_vec(), text.to_vec());
    }

    /// The function that `name.member()` calls, if `name` is exported by
    /// `scope`.
    pub(crate) fn function(
        &self,
        scope: &[u8],
        name: &[u8],
        member: &[u8],
        kind: &impl Fn(&[u8]) -> Option<Kind>,
    ) -> Option<Vec<u8>> {
        // An import of `./toc/index` names the file, one of `./toc` the folder.
        let (scope, _) = self.scopes.get_key_value(scope).or_else(|| {
            self.scopes.get_key_value(scope.strip_suffix(b".index")?)
        })?;
        let search = Search { table: self, kind };
        search.through(search.exported(scope, name, DEPTH), member, DEPTH)
    }
}

struct Search<'t, K> {
    table: &'t PassedValues,
    kind: &'t K,
}

impl<'t, K: Fn(&[u8]) -> Option<Kind>> Search<'t, K> {
    /// What the file of `scope` declares as `name`.
    fn declared(&self, scope: &'t [u8], name: &[u8]) -> Option<Value<'t>> {
        let qn = join(scope, name);
        if let Some(text) = self.table.made_of.get(&qn) {
            return Some(Value::Made(scope, text));
        }
        (self.kind)(&qn).map(|kind| Value::Symbol(qn, kind))
    }

    fn targets(
        &self,
        scope: &[u8],
        local: &[u8],
    ) -> impl Iterator<Item = &'t [u8]> {
        self.table
            .scopes
            .get(scope)
            .into_iter()
            .flat_map(|scope| &scope.imports)
            .filter(move |(name, _)| name == local)
            .map(|(_, target)| target.as_slice())
    }

    /// What `import { name } from` the file of `scope` gives.
    fn exported(
        &self,
        scope: &'t [u8],
        name: &[u8],
        depth: usize,
    ) -> Vec<Value<'t>> {
        self.passed(scope, name, depth, &mut Vec::new())
    }

    /// `seen` has the names already looked up, so that files that pass on each
    /// other's names do not multiply the work.
    fn passed(
        &self,
        scope: &'t [u8],
        name: &[u8],
        depth: usize,
        seen: &mut Vec<(&'t [u8], Vec<u8>)>,
    ) -> Vec<Value<'t>> {
        if seen.iter().any(|(s, n)| *s == scope && n == name) {
            return Vec::new();
        }
        seen.push((scope, name.to_vec()));
        if let Some(value) = self.declared(scope, name) {
            return vec![value];
        }
        let passes_on = self.table.scopes.get(scope).map(|s| &s.passes_on[..]);
        let (Some(passes_on), true) = (passes_on, depth > 0) else {
            return Vec::new();
        };
        let mut named = Vec::new();
        let mut from_all = Vec::new();
        for (what, part) in passes_on
            .split(|&b| b == b';')
            .filter_map(|entry| split(entry, b'@'))
        {
            let (alias, origin) = split(what, b'=').unwrap_or((what, what));
            if part.is_empty() {
                if alias != name {
                    continue;
                }
                if origin.starts_with(b"{") || origin.starts_with(b"new ") {
                    named.push(Value::Made(scope, origin));
                } else {
                    named.extend(self.local(scope, origin, depth - 1, seen));
                }
                continue;
            }
            for target in self.targets(scope, part) {
                match (alias == name, alias, origin) {
                    (true, _, b"*") => named.push(Value::All(target)),
                    (true, _, origin) => {
                        named.extend(self.passed(
                            target,
                            origin,
                            depth - 1,
                            seen,
                        ));
                    }
                    (false, b"*", _) => {
                        from_all.extend(self.passed(
                            target,
                            name,
                            depth - 1,
                            seen,
                        ));
                    }
                    _ => {}
                }
            }
        }
        // A name of its own goes before `export *`.
        if named.is_empty() { from_all } else { named }
    }

    /// What `name` means inside the file of `scope`.
    fn local(
        &self,
        scope: &'t [u8],
        name: &[u8],
        depth: usize,
        seen: &mut Vec<(&'t [u8], Vec<u8>)>,
    ) -> Vec<Value<'t>> {
        if let Some(value) = self.declared(scope, name) {
            return vec![value];
        }
        self.targets(scope, name)
            .flat_map(|target| match (self.kind)(target) {
                Some(kind) => vec![Value::Symbol(target.to_vec(), kind)],
                None if depth > 0 => self.passed(target, name, depth - 1, seen),
                None => Vec::new(),
            })
            .collect()
    }

    fn inside(
        &self,
        scope: &'t [u8],
        name: &[u8],
        depth: usize,
    ) -> Vec<Value<'t>> {
        self.local(scope, name, depth, &mut Vec::new())
    }

    /// The one function that `member` of these values is.
    fn through(
        &self,
        values: Vec<Value<'t>>,
        member: &[u8],
        depth: usize,
    ) -> Option<Vec<u8>> {
        let depth = depth.checked_sub(1)?;
        single(values.into_iter().filter_map(|value| match value {
            Value::Symbol(class, Kind::Class) => self.method(&class, member),
            Value::Symbol(_, Kind::Function) => None,
            Value::All(scope) => {
                self.callable(self.exported(scope, member, depth))
            }
            Value::Made(scope, text) => {
                self.made_member(scope, text, member, depth)
            }
        }))
    }

    fn method(&self, class: &[u8], member: &[u8]) -> Option<Vec<u8>> {
        let qn = join(class, member);
        ((self.kind)(&qn) == Some(Kind::Function)).then_some(qn)
    }

    fn callable(&self, values: Vec<Value<'t>>) -> Option<Vec<u8>> {
        single(values.into_iter().filter_map(|value| match value {
            Value::Symbol(qn, Kind::Function) => Some(qn),
            _ => None,
        }))
    }

    /// The function that `name` or `object.name` is inside the file of `scope`.
    fn reference(
        &self,
        scope: &'t [u8],
        text: &[u8],
        depth: usize,
    ) -> Option<Vec<u8>> {
        match split(text, b'.') {
            Some((object, member)) => {
                self.through(self.inside(scope, object, depth), member, depth)
            }
            None => self.callable(self.inside(scope, text, depth)),
        }
    }

    fn made_member(
        &self,
        scope: &'t [u8],
        text: &[u8],
        member: &[u8],
        depth: usize,
    ) -> Option<Vec<u8>> {
        if let Some(class) = text.strip_prefix(b"new ") {
            return single(
                self.inside(scope, class, depth).into_iter().filter_map(
                    |value| match value {
                        Value::Symbol(class, Kind::Class) => {
                            self.method(&class, member)
                        }
                        _ => None,
                    },
                ),
            );
        }
        let members = text.strip_prefix(b"{")?.strip_suffix(b"}")?;
        // As in the language, the last one wins.
        for part in members.rsplit(|&b| b == b',') {
            if let Some(object) = part.strip_prefix(b"...") {
                let found = match split(object, b'.') {
                    Some(_) => None,
                    None => self.through(
                        self.inside(scope, object, depth),
                        member,
                        depth,
                    ),
                };
                if found.is_some() {
                    return found;
                }
                continue;
            }
            let (key, from) = split(part, b'=').unwrap_or((part, part));
            if key == member {
                return self.reference(scope, from, depth);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FUNCTIONS: &[&str] = &[
        "p.toc.insert.insert",
        "p.toc.remove.remove",
        "p.mailer.Mailer.send",
        "p.other.Other.insert",
        "p.other.Other.send",
    ];

    fn kind(qn: &[u8]) -> Option<Kind> {
        let qn = std::str::from_utf8(qn).unwrap();
        if FUNCTIONS.contains(&qn) {
            Some(Kind::Function)
        } else {
            ["p.mailer.Mailer", "p.other.Other"]
                .contains(&qn)
                .then_some(Kind::Class)
        }
    }

    fn table(
        passes_on: &[(&str, &str)],
        imports: &[(&str, &str, &str)],
        made_of: &[(&str, &str)],
    ) -> PassedValues {
        let mut table = PassedValues::default();
        for (scope, text) in passes_on {
            table.file(scope.as_bytes(), text.as_bytes());
        }
        for (scope, local, target) in imports {
            table.import(scope.as_bytes(), local.as_bytes(), target.as_bytes());
        }
        for (variable, text) in made_of {
            table.make(variable.as_bytes(), text.as_bytes());
        }
        table
    }

    fn find(table: &PassedValues, call: [&str; 3]) -> Option<String> {
        let [scope, name, member] = call.map(str::as_bytes);
        table
            .function(scope, name, member, &kind)
            .map(|qn| String::from_utf8(qn).unwrap())
    }

    #[test]
    fn object_of_functions_from_another_file() {
        let table = table(
            &[("p.hub", "Toc@toc;Index=Toc@toc;All=*@insert;*@mail")],
            &[
                ("p.toc", "insert", "p.toc.insert"),
                ("p.toc", "remove", "p.toc.remove"),
                ("p.toc", "base", "p.base"),
                ("p.base", "remove", "p.toc.remove"),
                ("p.hub", "toc", "p.toc"),
                ("p.hub", "insert", "p.toc.insert"),
                ("p.hub", "mail", "p.mail"),
                ("p.mail", "Mailer", "p.mailer"),
            ],
            &[
                ("p.toc.Toc", "{...base,insert,drop=remove}"),
                ("p.base.base", "{remove,insert=remove}"),
                ("p.mail.mail", "new Mailer"),
            ],
        );
        let insert = Some("p.toc.insert.insert".to_owned());
        let remove = Some("p.toc.remove.remove".to_owned());
        assert_eq!(find(&table, ["p.toc", "Toc", "insert"]), insert);
        assert_eq!(find(&table, ["p.toc", "Toc", "drop"]), remove);
        assert_eq!(find(&table, ["p.toc", "Toc", "remove"]), remove);
        assert_eq!(find(&table, ["p.toc", "Toc", "send"]), None);
        assert_eq!(find(&table, ["p.hub", "Toc", "insert"]), insert);
        assert_eq!(find(&table, ["p.hub", "Index", "insert"]), insert);
        assert_eq!(find(&table, ["p.hub", "All", "insert"]), insert);
        assert_eq!(
            find(&table, ["p.hub", "mail", "send"]),
            Some("p.mailer.Mailer.send".to_owned())
        );
        assert_eq!(find(&table, ["p.hub", "unknown", "send"]), None);
    }

    #[test]
    fn values_of_the_file_itself() {
        let table = table(
            &[
                ("p.made", "default=new Mailer@;area=mail@;Toc@"),
                ("p.lib", "mail=default@made;area@made;Toc@made"),
            ],
            &[
                ("p.made", "Mailer", "p.mailer"),
                ("p.made", "Toc", "p.toc"),
                ("p.toc", "insert", "p.toc.insert"),
                ("p.toc", "remove", "p.toc.remove"),
                ("p.lib", "made", "p.made"),
            ],
            &[
                ("p.made.mail", "new Mailer"),
                ("p.toc.Toc", "{...Base,insert=}"),
                ("p.toc.Base", "{insert,remove}"),
            ],
        );
        let send = Some("p.mailer.Mailer.send".to_owned());
        let remove = Some("p.toc.remove.remove".to_owned());
        assert_eq!(find(&table, ["p.lib", "mail", "send"]), send);
        assert_eq!(find(&table, ["p.lib", "area", "send"]), send);
        assert_eq!(find(&table, ["p.lib", "Toc", "remove"]), remove);
        // The object has an `insert` of its own, before that of the base.
        assert_eq!(find(&table, ["p.lib", "Toc", "insert"]), None);
    }

    #[test]
    fn two_answers_and_circles_give_none() {
        let table = table(
            &[("p.hub", "*@a;*@b"), ("p.a", "*@hub"), ("p.b", "*@hub")],
            &[
                ("p.hub", "a", "p.a"),
                ("p.hub", "b", "p.b"),
                ("p.a", "hub", "p.hub"),
                ("p.b", "hub", "p.hub"),
                ("p.a", "insert", "p.toc.insert"),
                ("p.b", "remove", "p.toc.remove"),
            ],
            &[
                ("p.a.Toc", "{call=insert}"),
                ("p.b.Toc", "{call=remove}"),
                ("p.a.self", "{...self}"),
            ],
        );
        assert_eq!(find(&table, ["p.hub", "Toc", "call"]), None);
        assert_eq!(find(&table, ["p.hub", "unknown", "call"]), None);
        assert_eq!(find(&table, ["p.a", "self", "call"]), None);
    }
}
