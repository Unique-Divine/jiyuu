//! Finds the function behind `Toc.insert()` if `Toc` is imported and its
//! functions come from yet another file.
//!
//! The texts are those of `internal/cbm/passed_values.rs`. A name is looked up
//! in a scope: the qualified name of a file, or of its folder for an index
//! file, which is what stands before the names of its symbols.

use crate::import_path::stem;
use std::collections::HashMap;

/// Files that pass a name on from one to the next, and objects in objects.
const DEPTH: usize = 8;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Function,
    Class,
    /// A variable: there is such a name, and no more is known.
    Other,
}

/// An import edge of a file.
struct Import {
    local: Vec<u8>,
    scope: Vec<u8>,
    path: Vec<u8>,
}

#[derive(Default)]
struct Scope {
    path: Vec<u8>,
    passes_on: Vec<u8>,
    imports: Vec<Import>,
    /// `toc.ts` and `toc/index.ts` have the same scope.
    shared: bool,
}

#[derive(Default)]
pub(crate) struct PassedValues {
    scopes: HashMap<Vec<u8>, Scope>,
    made_of: HashMap<Vec<u8>, Vec<u8>>,
}

#[derive(Clone)]
enum Value<'t> {
    /// A function or a class.
    Symbol(Vec<u8>, Kind),
    /// A variable: the scope of its file, its name, which is empty for a
    /// default export, and what it is made of.
    Made(&'t [u8], Vec<u8>, &'t [u8]),
    /// `import * as` or `export * as`: all names of a scope.
    All(&'t [u8]),
    Unknown,
}

/// What a value has under the name of a member.
#[derive(Clone, PartialEq)]
enum Member {
    Is(Vec<u8>),
    Absent,
    /// It can have such a member, so nothing else can be the answer.
    Unknown,
}

fn join(scope: &[u8], name: &[u8]) -> Vec<u8> {
    [scope, b".", name].concat()
}

fn split(text: &[u8], at: u8) -> Option<(&[u8], &[u8])> {
    let dot = text.iter().position(|&b| b == at)?;
    Some((&text[..dot], &text[dot + 1..]))
}

/// The member if all values agree on it.
fn single(mut found: impl Iterator<Item = Member>) -> Member {
    let Some(first) = found.next() else {
        return Member::Unknown;
    };
    if found.all(|other| other == first) {
        first
    } else {
        Member::Unknown
    }
}

/// Is `file` what a relative path in a file at `source` names?
fn is_target(source: &[u8], path: &[u8], file: &[u8]) -> bool {
    let mut parts: Vec<&[u8]> = source.split(|&b| b == b'/').collect();
    parts.pop();
    for part in path.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                if parts.pop().is_none() {
                    return false;
                }
            }
            _ => parts.push(part),
        }
    }
    let wanted = parts.join(&b'/');
    // `index.ts` at the top of the project has no folder before it.
    let bare = |path| match stem(path) {
        b"index" => Vec::new(),
        path => path.to_vec(),
    };
    // `./kit.js` can also be `kit.js.ts`.
    let name = file
        .iter()
        .rposition(|&b| b == b'.')
        .map(|dot| &file[..dot]);
    file == wanted || bare(file) == bare(&wanted) || name == Some(&wanted)
}

/// Entries of a list of `names@path`.
fn entries(text: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    text.split(|&b| b == b';')
        .filter_map(|entry| split(entry, b'@'))
}

/// The entries of a file for itself, one name each.
fn own(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    entries(text)
        .filter(|(_, path)| path.is_empty())
        .map(|(name, _)| name)
}

/// The names of each other file, with the path of the file.
fn from_others(text: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    entries(text).filter(|(_, path)| !path.is_empty()).flat_map(
        |(names, path)| {
            names.split(|&b| b == b',').map(move |name| (name, path))
        },
    )
}

impl PassedValues {
    /// Starts the file at `path` again: without imports, and with what it
    /// passes on.
    pub(crate) fn file(&mut self, scope: &[u8], path: &[u8], passes_on: &[u8]) {
        let scope = self.scopes.entry(scope.to_vec()).or_default();
        scope.shared |= !scope.path.is_empty() && scope.path != path;
        scope.path = path.to_vec();
        scope.passes_on = passes_on.to_vec();
        scope.imports.clear();
    }

    /// The file of `scope` imports the file at `path`, which has the scope
    /// `target`.
    pub(crate) fn import(
        &mut self,
        scope: &[u8],
        local: &[u8],
        target: &[u8],
        path: &[u8],
    ) {
        let imports =
            &mut self.scopes.entry(scope.to_vec()).or_default().imports;
        imports.push(Import {
            local: local.to_vec(),
            scope: target.to_vec(),
            path: path.to_vec(),
        });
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
        match search.through(search.exported(scope, name, DEPTH), member, DEPTH)
        {
            Member::Is(function) => Some(function),
            _ => None,
        }
    }
}

struct Search<'t, K> {
    table: &'t PassedValues,
    kind: &'t K,
}

impl<'t, K: Fn(&[u8]) -> Option<Kind>> Search<'t, K> {
    fn passes_on(&self, scope: &[u8]) -> &'t [u8] {
        self.table.scopes.get(scope).map_or(b"", |s| &s.passes_on)
    }

    /// Whether names of the file can be missing in the list.
    fn is_incomplete(&self, scope: &[u8]) -> bool {
        self.table.scopes.get(scope).is_some_and(|s| s.shared)
            || own(self.passes_on(scope)).any(|name| name == b"?")
    }

    /// What the file of `scope` declares as `name`.
    fn declared(&self, scope: &'t [u8], name: &[u8]) -> Option<Value<'t>> {
        let qn = join(scope, name);
        if let Some(text) = self.table.made_of.get(&qn) {
            return Some(Value::Made(scope, name.to_vec(), text));
        }
        (self.kind)(&qn).map(|kind| match kind {
            Kind::Other => Value::Unknown,
            kind => Value::Symbol(qn, kind),
        })
    }

    /// The scope of the file at `path`, as a file of `scope` writes it. `None`
    /// if it is not in the index or not certain.
    fn target(&self, scope: &[u8], path: &[u8]) -> Option<&'t [u8]> {
        let file = self.table.scopes.get(scope)?;
        let relative = path.starts_with(b".");
        let last = path
            .rsplit(|b| matches!(b, b'/' | b'.' | b':' | b'\\'))
            .next()?;
        // `from 'kit'` is a package. A folder `kit` of the project is found by
        // its name only.
        let is_package =
            !path.contains(&b'/') && path[0].is_ascii_alphanumeric();
        let same_edge = |other: &[u8]| other != path && other.ends_with(last);
        if !relative
            && (is_package
                || from_others(&file.passes_on).any(|(name, other)| {
                    !name.starts_with(b":") && same_edge(other)
                }))
        {
            return None;
        }
        let names: Vec<_> = from_others(&file.passes_on)
            .filter(|(_, other)| *other == path)
            .filter_map(|(name, _)| split(name.strip_prefix(b":")?, b'='))
            .map(|(local, _)| local)
            .collect();
        let mut found = file
            .imports
            .iter()
            .filter(|import| {
                if relative {
                    is_target(&file.path, path, &import.path)
                } else {
                    import.local == last || names.contains(&&import.local[..])
                }
            })
            .map(|import| import.scope.as_slice());
        let first = found.next()?;
        found.all(|other| other == first).then_some(first)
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
    /// other's names do not multiply the work. Empty if there is no such name.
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
        let Some(depth) = depth.checked_sub(1) else {
            return vec![Value::Unknown];
        };
        let passes_on = self.passes_on(scope);
        // A name in a list goes before what the file declares: both are there
        // if it is the name of a type as well.
        let listed = own(passes_on).find_map(|entry| {
            let (alias, origin) = split(entry, b'=').unwrap_or((entry, entry));
            (alias == name).then_some(origin)
        });
        if let Some(origin) = listed {
            if origin.starts_with(b"{") || origin.starts_with(b"new ") {
                return vec![Value::Made(scope, Vec::new(), origin)];
            }
            if let Some(callable) = origin.strip_prefix(b"~") {
                let value = self.declared(scope, callable);
                return vec![value.unwrap_or(Value::Unknown)];
            }
            return self.local(scope, origin, depth, seen);
        }
        let named = from_others(passes_on).find_map(|(entry, path)| {
            let (alias, origin) = split(entry, b'=').unwrap_or((entry, entry));
            (alias == name).then_some((origin, path))
        });
        if let Some((origin, path)) = named {
            return self.of_file(scope, origin, path, depth, seen);
        }
        if let Some(value) = self.declared(scope, name) {
            return vec![value];
        }
        // `export *` leaves out the default.
        if name == b"default" {
            return vec![Value::Unknown];
        }
        let mut found = Vec::new();
        for (_, path) in from_others(passes_on).filter(|(name, _)| *name == b"*")
        {
            // Nothing is known of the names of a package.
            if let Some(target) = self.target(scope, path) {
                found.extend(self.passed(target, name, depth, seen));
            }
        }
        if !found.is_empty() && self.is_incomplete(scope) {
            return vec![Value::Unknown];
        }
        found
    }

    /// The export `name` of the file at `path`, or all of it for `*`.
    fn of_file(
        &self,
        scope: &[u8],
        name: &[u8],
        path: &[u8],
        depth: usize,
        seen: &mut Vec<(&'t [u8], Vec<u8>)>,
    ) -> Vec<Value<'t>> {
        let Some(target) = self.target(scope, path) else {
            return vec![Value::Unknown];
        };
        if name == b"*" {
            return vec![Value::All(target)];
        }
        let found = self.passed(target, name, depth, seen);
        if found.is_empty() {
            vec![Value::Unknown]
        } else {
            found
        }
    }

    /// What `name` means inside the file of `scope`.
    fn local(
        &self,
        scope: &'t [u8],
        name: &[u8],
        depth: usize,
        seen: &mut Vec<(&'t [u8], Vec<u8>)>,
    ) -> Vec<Value<'t>> {
        let import =
            from_others(self.passes_on(scope)).find_map(|(entry, path)| {
                let (local, exported) = split(entry.strip_prefix(b":")?, b'=')?;
                (local == name).then_some((exported, path))
            });
        match import {
            Some((exported, path)) => {
                self.of_file(scope, exported, path, depth, seen)
            }
            None => vec![self.declared(scope, name).unwrap_or(Value::Unknown)],
        }
    }

    fn inside(
        &self,
        scope: &'t [u8],
        name: &[u8],
        depth: usize,
    ) -> Vec<Value<'t>> {
        self.local(scope, name, depth, &mut Vec::new())
    }

    /// What `member` of these values is.
    fn through(
        &self,
        values: Vec<Value<'t>>,
        member: &[u8],
        depth: usize,
    ) -> Member {
        let Some(depth) = depth.checked_sub(1) else {
            return Member::Unknown;
        };
        single(values.into_iter().map(|value| match value {
            Value::Symbol(class, Kind::Class) => self.method(&class, member),
            Value::All(scope) => {
                self.callable(self.exported(scope, member, depth))
            }
            Value::Made(scope, name, text) => {
                self.made_member(scope, &name, text, member, depth)
            }
            Value::Symbol(..) | Value::Unknown => Member::Unknown,
        }))
    }

    fn method(&self, class: &[u8], member: &[u8]) -> Member {
        let qn = join(class, member);
        if (self.kind)(&qn) == Some(Kind::Function) {
            Member::Is(qn)
        } else {
            Member::Unknown
        }
    }

    fn callable(&self, values: Vec<Value<'t>>) -> Member {
        single(values.into_iter().map(|value| match value {
            Value::Symbol(qn, Kind::Function) => Member::Is(qn),
            _ => Member::Unknown,
        }))
    }

    /// The function that `name` or `object.name` is inside the file of `scope`.
    fn reference(&self, scope: &'t [u8], text: &[u8], depth: usize) -> Member {
        let found = match split(text, b'.') {
            Some((object, member)) => {
                self.through(self.inside(scope, object, depth), member, depth)
            }
            None => self.callable(self.inside(scope, text, depth)),
        };
        match found {
            Member::Absent => Member::Unknown,
            found => found,
        }
    }

    /// Whether the variable, or this member of it, gets another value later.
    fn is_changed(&self, scope: &[u8], variable: &[u8], member: &[u8]) -> bool {
        own(self.passes_on(scope))
            .filter_map(|entry| entry.strip_prefix(b"!"))
            .any(|changed| match split(changed, b'.') {
                Some((object, part)) => {
                    object == variable && (part == b"*" || part == member)
                }
                None => changed == variable,
            })
    }

    fn made_member(
        &self,
        scope: &'t [u8],
        variable: &[u8],
        text: &[u8],
        member: &[u8],
        depth: usize,
    ) -> Member {
        if self.is_incomplete(scope) || self.is_changed(scope, variable, member)
        {
            return Member::Unknown;
        }
        if let Some(class) = text.strip_prefix(b"new ") {
            return single(self.class(scope, class, depth).into_iter().map(
                |value| match value {
                    Value::Symbol(class, Kind::Class) => {
                        self.method(&class, member)
                    }
                    _ => Member::Unknown,
                },
            ));
        }
        let members = text
            .strip_prefix(b"{")
            .and_then(|text| text.strip_suffix(b"}"))
            .unwrap_or(b"?");
        // As in the language, the last one wins.
        for part in members.rsplit(|&b| b == b',') {
            if part == b"?" {
                return Member::Unknown;
            }
            if let Some(object) = part.strip_prefix(b"...") {
                match self.spread(scope, object, member, depth) {
                    Member::Absent => continue,
                    found => return found,
                }
            }
            let (key, from) = split(part, b'=').unwrap_or((part, part));
            if key == member {
                return self.reference(scope, from, depth);
            }
        }
        Member::Absent
    }

    /// The class in `new Mailer()`.
    fn class(
        &self,
        scope: &'t [u8],
        class: &[u8],
        depth: usize,
    ) -> Vec<Value<'t>> {
        if let Some((object, class)) = split(class, b'.') {
            return match &self.inside(scope, object, depth)[..] {
                [Value::All(scope)] => self.exported(scope, class, depth),
                _ => Vec::new(),
            };
        }
        self.inside(scope, class, depth)
    }

    /// What `{ ...object }` takes from the object. The methods of a class are
    /// not among it.
    fn spread(
        &self,
        scope: &'t [u8],
        object: &[u8],
        member: &[u8],
        depth: usize,
    ) -> Member {
        if object.contains(&b'.') {
            return Member::Unknown;
        }
        let values = self.inside(scope, object, depth);
        let known = values.iter().all(|value| match value {
            Value::Made(_, _, text) => text.starts_with(b"{"),
            Value::All(_) => true,
            _ => false,
        });
        if known {
            self.through(values, member, depth)
        } else {
            Member::Unknown
        }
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

    /// The imports of a file: local name and target.
    type Edges<'a> = &'a [(&'a str, &'a str)];

    fn kind(qn: &[u8]) -> Option<Kind> {
        let qn = std::str::from_utf8(qn).unwrap();
        if FUNCTIONS.contains(&qn) {
            Some(Kind::Function)
        } else if ["p.mailer.Mailer", "p.other.Other"].contains(&qn) {
            Some(Kind::Class)
        } else {
            ["p.far.Toc", "p.far.mail"]
                .contains(&qn)
                .then_some(Kind::Other)
        }
    }

    /// Files with what they pass on, and their import edges as the local name
    /// and the file. `index.ts` has the scope of its folder.
    fn table(
        files: &[(&str, &str, Edges<'_>)],
        made_of: &[(&str, &str)],
    ) -> PassedValues {
        let scope = |path: &str| {
            let path = stem(path.as_bytes());
            [b"p.", path]
                .concat()
                .iter()
                .map(|&b| match b {
                    b'/' => b'.',
                    b => b,
                })
                .collect::<Vec<u8>>()
        };
        let mut table = PassedValues::default();
        for (path, text, imports) in files {
            let from = scope(path);
            table.file(&from, path.as_bytes(), text.as_bytes());
            for (local, file) in *imports {
                let target = scope(file);
                table.import(&from, local.as_bytes(), &target, file.as_bytes());
            }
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

    const INSERT: Option<&str> = Some("p.toc.insert.insert");
    const REMOVE: Option<&str> = Some("p.toc.remove.remove");
    const SEND: Option<&str> = Some("p.mailer.Mailer.send");

    /// `Toc` of `toc/index.ts` is `{text}`, with `insert` and `remove` of the
    /// files with these names.
    fn toc(text: &str, member: &str) -> Option<String> {
        let table = table(
            &[
                (
                    "toc/index.ts",
                    ":insert=insert@./insert;:remove=remove@./remove.js;\
                     :base=base@../base;:all=*@./insert",
                    &[
                        ("insert", "toc/insert.ts"),
                        ("remove", "toc/remove.ts"),
                        ("base", "base.ts"),
                        ("all", "toc/insert.ts"),
                    ],
                ),
                (
                    "base.ts",
                    ":remove=remove@./toc/remove",
                    &[("remove", "toc/remove.ts")],
                ),
            ],
            &[("p.toc.Toc", text), ("p.base.base", "{remove,own=}")],
        );
        find(&table, ["p.toc", "Toc", member])
    }

    #[test]
    fn the_last_member_with_a_name_counts() {
        for (text, member, wanted) in [
            ("{insert}", "insert", INSERT),
            ("{drop=remove}", "drop", REMOVE),
            ("{drop=remove}", "remove", None),
            ("{insert}", "send", None),
            ("{insert,...base}", "insert", INSERT),
            ("{...base,insert}", "remove", REMOVE),
            ("{own=insert,...base}", "own", None),
            ("{...base,own=insert}", "own", INSERT),
            ("{insert,insert=}", "insert", None),
            ("{insert,?}", "insert", None),
            ("{?,insert}", "insert", INSERT),
            ("{insert,...unknown}", "insert", None),
            ("{put=all.insert}", "put", INSERT),
            ("{...all}", "insert", INSERT),
            ("{remove,...all}", "remove", None),
        ] {
            assert_eq!(toc(text, member).as_deref(), wanted, "{text} {member}");
        }
    }

    #[test]
    fn names_go_through_files() {
        let table = table(
            &[
                (
                    "hub.ts",
                    "Toc,Index=Toc@./toc;All=*@./toc/insert;*@./mail;\
                     mark=default@./made;area@./made",
                    &[
                        ("toc", "toc/index.ts"),
                        ("insert", "toc/insert.ts"),
                        ("mail", "mail.ts"),
                        ("made", "made.ts"),
                    ],
                ),
                (
                    "toc/index.ts",
                    ":insert=insert@./insert",
                    &[("insert", "toc/insert.ts")],
                ),
                (
                    "mail.ts",
                    ":Mailer=Mailer@./mailer",
                    &[("Mailer", "mailer.ts")],
                ),
                (
                    "made.ts",
                    "default=new Post@;area=mail@;:Post=Mailer@./mailer",
                    &[("Post", "mailer.ts")],
                ),
            ],
            &[
                ("p.toc.Toc", "{insert}"),
                ("p.mail.mail", "new Mailer"),
                ("p.made.mail", "new Post"),
            ],
        );
        for (name, member, wanted) in [
            ("Toc", "insert", INSERT),
            ("Index", "insert", INSERT),
            ("All", "insert", INSERT),
            ("mail", "send", SEND),
            ("mark", "send", SEND),
            ("area", "send", SEND),
            ("unknown", "send", None),
        ] {
            let found = find(&table, ["p.hub", name, member]);
            assert_eq!(found.as_deref(), wanted, "{name}");
        }
    }

    #[test]
    fn an_import_keeps_the_name_of_the_other_file() {
        // The file has an `insert` of its own in each case.
        let named = |text: &str, default: &str| {
            let table = table(
                &[
                    (
                        "toc/index.ts",
                        text,
                        &[
                            ("insert", "toc/insert.ts"),
                            ("remove", "toc/insert.ts"),
                        ],
                    ),
                    (
                        "toc/insert.ts",
                        &format!("default={default}@;remove@./remove"),
                        &[("remove", "toc/remove.ts")],
                    ),
                ],
                &[("p.toc.Toc", "{insert}")],
            );
            find(&table, ["p.toc", "Toc", "insert"])
        };
        let swapped = ":insert=remove@./insert";
        assert_eq!(named(swapped, "").as_deref(), REMOVE);
        let default = ":insert=default@./insert";
        assert_eq!(named(default, "~insert").as_deref(), INSERT);
        assert_eq!(named(default, "").as_deref(), None);
        assert_eq!(named("", "~insert").as_deref(), None);
    }

    #[test]
    fn a_path_names_one_file() {
        let hub = |text: &str, edges: &[(&str, &str)]| {
            let table = table(
                &[("hub.ts", text, edges)],
                &[("p.b.kit.Toc", "{...self}"), ("p.b.kit.mail", "{send=}")],
            );
            let file = table.scopes.get(&b"p.hub"[..]).unwrap();
            let paths = from_others(&file.passes_on).map(|(_, path)| path);
            let search = Search {
                table: &table,
                kind: &kind,
            };
            paths
                .map(|path| {
                    search
                        .target(b"p.hub", path)
                        .map(|scope| String::from_utf8(scope.to_vec()).unwrap())
                })
                .collect::<Vec<_>>()
        };
        let both = [("kit", "a/kit.ts"), ("kit", "b/kit.ts")];
        let a = Some("p.a.kit".to_owned());
        let b = Some("p.b.kit".to_owned());
        assert_eq!(hub("x@./a/kit;y@./b/kit", &both), [a.clone(), b]);
        assert_eq!(hub("x@./a/kit;y@./b/kit", &both[..1]), [a.clone(), None]);
        // The file is gone, and the edge leads to another one.
        assert_eq!(hub("x@./kit", &both[..1]), [None]);
        assert_eq!(hub("x@@/a/kit", &both[..1]), [a]);
        assert_eq!(hub("x@@/a/kit;y@@/b/kit", &both[..1]), [None, None]);
        assert_eq!(hub("x@@/a/kit", &both), [None]);
        // A package.
        assert_eq!(hub("x@kit", &both[..1]), [None]);
    }

    #[test]
    fn a_name_of_its_own_goes_before_all_names_of_others() {
        let hub = |own: &str, other: &str| {
            let table = table(
                &[
                    (
                        "far.ts",
                        &format!("{own}*@./toc;*@./other"),
                        &[("toc", "toc/index.ts"), ("other", other)],
                    ),
                    (
                        "toc/index.ts",
                        ":insert=insert@./insert",
                        &[("insert", "toc/insert.ts")],
                    ),
                ],
                &[("p.toc.Kit", "{insert}"), ("p.toc.Toc", "{insert}")],
            );
            ["Kit", "Toc"]
                .map(|name| find(&table, ["p.far", name, "insert"]).is_some())
        };
        // `p.far.Toc` is a variable of which nothing is known.
        assert_eq!(hub("", "mail.ts"), [true, false]);
        assert_eq!(hub("Kit=made@;", "mail.ts"), [false, false]);
        assert_eq!(hub("Kit@outside;", "mail.ts"), [false, false]);
        assert_eq!(hub("?@;", "mail.ts"), [false, false]);
    }

    #[test]
    fn a_value_that_changes_later_is_unknown() {
        let changed = |text: &str| {
            let table = table(
                &[(
                    "toc/index.ts",
                    &format!(":insert=insert@./insert{text}"),
                    &[("insert", "toc/insert.ts")],
                )],
                &[("p.toc.Toc", "{insert}")],
            );
            find(&table, ["p.toc", "Toc", "insert"]).is_none()
        };
        for text in [";!Toc@", ";!Toc.insert@", ";!Toc.*@", ";?@"] {
            assert!(changed(text), "{text}");
        }
        for text in ["", ";!Other@", ";!Toc.remove@"] {
            assert!(!changed(text), "{text}");
        }
    }

    #[test]
    fn two_answers_and_circles_give_none() {
        let table = table(
            &[
                ("hub.ts", "*@./a;*@./b", &[("a", "a.ts"), ("b", "b.ts")]),
                (
                    "a.ts",
                    "*@./hub;:insert=insert@./toc/insert",
                    &[("hub", "hub.ts"), ("insert", "toc/insert.ts")],
                ),
                (
                    "b.ts",
                    "*@./hub;:remove=remove@./toc/remove",
                    &[("hub", "hub.ts"), ("remove", "toc/remove.ts")],
                ),
            ],
            &[
                ("p.a.Toc", "{call=insert}"),
                ("p.b.Toc", "{call=remove}"),
                ("p.a.self", "{...self}"),
            ],
        );
        assert_eq!(find(&table, ["p.a", "Toc", "call"]).as_deref(), INSERT);
        assert_eq!(find(&table, ["p.hub", "Toc", "call"]), None);
        assert_eq!(find(&table, ["p.hub", "unknown", "call"]), None);
        assert_eq!(find(&table, ["p.a", "self", "call"]), None);
    }
}
