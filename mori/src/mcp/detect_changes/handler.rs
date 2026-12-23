//! Tool detect_changes: the request rules and the order of its checks.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use super::arguments::{
    Page, Pages, SeedRequest, Walk, bounded, direction, int,
};
use super::cursor::{Cursors, QueryHash};
use super::git::{CANCELLED, Git, Unresolved, is_revision, quotable};
use super::native::{self, Failure, GraphRequest, TestConfig};
use super::render::Answer;
use super::snapshot::{Snapshot, State};
use super::{Graph, MODULE_CAP};
use crate::architecture::native::Schema;
use crate::request::{Arguments, Reply, Request, Store, serve};

const DEFAULT_DEPTH: c_int = 2;
const BYTES_PER_TOKEN: usize = 4;
const MAX_PATH: usize = 4096;
const MAX_MESSAGE: usize = 2048;

/// Tool detect_changes.
///
/// # Safety
/// As for [`serve`].
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_mcp_detect_changes(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher passes its live server and the tool arguments.
    unsafe {
        serve(server, arguments, c"detect_changes failed", |request| {
            detect_changes(request).unwrap_or_else(|reply| reply)
        })
    }
}

fn refuse(message: &CStr) -> Reply {
    Reply::error(message)
}

fn detect_changes(request: &Request<'_>) -> Result<Reply, Reply> {
    let project = request.project();
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let scope = arguments.string("scope");
    let depth = native::clamp_depth(int(&arguments, "depth", DEFAULT_DEPTH));
    let given_base = arguments
        .string("since")
        .filter(|since| !since.is_empty())
        .or_else(|| arguments.string("base_branch"));
    if given_base.as_deref().is_some_and(|base| !is_revision(base)) {
        return Err(refuse(c"base_branch contains invalid characters"));
    }
    let (root, store) = request.root(project.as_deref())?;
    let project = project.unwrap_or_default();
    if !quotable(&root) {
        return Err(refuse(c"project path contains invalid characters"));
    }
    let git = Git {
        request,
        root: &root,
    };
    let base = Base::resolve(&git, given_base);
    if scope.as_deref() == Some(c"tests") {
        return test_impact(&arguments, &root, &base.name);
    }

    // The generation is part of every snapshot, so check it before git runs.
    let generation = native::generation(&store).ok_or_else(|| {
        refuse(c"index_metadata_error: generation metadata is unreadable; reindex before detecting changes")
    })?;
    let error = |message: CString| refuse(&message);
    let direction = direction(&arguments).map_err(error)?;
    let walk =
        Walk::parse(&arguments, &direction, || edge_types(&store, &project))
            .map_err(error)?;
    let mut seeds = SeedRequest::parse(&arguments).map_err(error)?;

    let revisions = git
        .revisions(&base.name)
        .map_err(|unresolved| base.unresolved(&unresolved))?;
    let merge_base = git.merge_base(&revisions).map_err(refuse)?;
    let files = git.changed_files(&merge_base, &revisions).map_err(refuse)?;

    let mut pages = Pages::parse(&arguments, MODULE_CAP as c_int);
    let want_symbols =
        scope.is_none_or(|scope| [c"symbols", c"impact"].contains(&&*scope));
    let config = seeds
        .product
        .then(|| test_config(&root, &seeds.config_path))
        .transpose()?;
    let graph = if want_symbols || seeds.list {
        Graph::read(&GraphRequest {
            store: store.as_ptr(),
            project: &project,
            files: &files,
            hunks: &git.changed_hunks(&merge_base, &revisions),
            product_config: config.as_ref(),
            list_seeds: seeds.list,
            want_symbols,
            direction: &direction,
            depth,
            walk: walk.as_ref(),
        })
        .map_err(refuse)?
    } else {
        Graph::default()
    };
    let snapshot = Snapshot::take(
        request,
        &State {
            root: &root,
            revisions: &revisions,
            merge_base: &merge_base,
            generation: &generation,
            files: &files,
            graph: &graph,
            seeds: seeds.list,
        },
    );
    let query = Query {
        project: &project,
        base: &base.name,
        want_symbols,
        direction: &direction,
        depth,
        walk: walk.as_ref(),
        seeds: &seeds,
        config: config.as_ref(),
    }
    .hash();
    let cursors = Cursors {
        snapshot: &snapshot.id,
        query,
    };
    let mut lists = [
        ("changed", 'c', &mut pages.changed),
        ("impact", 'i', &mut pages.impacted),
        ("module", 'm', &mut pages.modules),
        ("seed", 's', &mut seeds.page),
    ];
    if !snapshot.complete
        && lists.iter().any(|(_, _, page)| !page.cursor.is_empty())
    {
        return Err(refuse(c"snapshot_unavailable: changed file bytes could not be fingerprinted — rerun without the cursor after the files are readable"));
    }
    for (name, stream, page) in &mut lists {
        follow(&cursors, name, *stream, page).map_err(error)?;
    }

    let answer = Answer {
        base: &base.name,
        merge_base: &merge_base,
        direction: &direction,
        walk: walk.as_ref(),
        files: &files,
        graph: &graph,
        cursors: snapshot.complete.then_some(cursors),
        list_seeds: seeds.list,
        want_symbols,
        json: arguments.string("format").as_deref() == Some(c"json"),
        max_bytes: pages.output_tokens as usize * BYTES_PER_TOKEN,
    };
    Ok(Reply::text(&answer.render(
        &pages.changed,
        &seeds.page,
        &pages.impacted,
        &pages.modules,
    )))
}

/// The revision to compare with.
struct Base {
    name: CString,
    source: Source,
}

#[derive(Clone, Copy)]
enum Source {
    Request,
    Repository,
    /// The repository has no candidate either.
    Fallback,
}

impl Base {
    fn resolve(git: &Git<'_>, given: Option<CString>) -> Self {
        let (name, source) = match given {
            Some(name) => (name, Source::Request),
            None => match git.default_base() {
                Some(name) => (name, Source::Repository),
                None => (c"main".to_owned(), Source::Fallback),
            },
        };
        Self { name, source }
    }

    fn unresolved(&self, reason: &Unresolved) -> Reply {
        // Name the revision that was tried, above all when the request did not.
        let (before, after) = match (reason, self.source) {
            (Unresolved::Child(Failure::Cancelled), _) => {
                return refuse(CANCELLED);
            }
            (Unresolved::Child(Failure::Child), _) => {
                return refuse(c"git revision resolution failed: the contained command could not complete");
            }
            (Unresolved::Prefix, _) => {
                return refuse(c"git revision resolution failed: the project root's path inside the Git worktree could not be determined");
            }
            (_, Source::Request) => {
                ("base_branch \"", "\" or HEAD is not a commit")
            }
            (_, Source::Repository) => (
                "default base \"",
                "\" or HEAD is not a commit; pass base_branch",
            ),
            (_, Source::Fallback) => (
                "no default base found (tried origin/HEAD, main, master and the upstream; fell back to \"",
                "\"), or HEAD is not a commit; pass base_branch",
            ),
        };
        let message = [
            b"git revision resolution failed: ",
            before.as_bytes(),
            self.name.to_bytes(),
            after.as_bytes(),
        ]
        .concat();
        refuse(&bounded(message, MAX_MESSAGE))
    }
}

fn edge_types(store: &Store<'_>, project: &CStr) -> Option<Vec<CString>> {
    let schema = Schema::try_read(store, project)?;
    let types = schema.edge_types().iter();
    Some(types.map(|row| row.name.get().to_owned()).collect())
}

/// `path` below `root`, unless it is absolute.
fn below(root: &CStr, path: &CStr) -> CString {
    if native::is_absolute(path) {
        return path.to_owned();
    }
    let path = [root.to_bytes(), b"/", path.to_bytes()].concat();
    CString::new(path).expect("C strings have no NUL")
}

/// The project's own configuration may be absent; one that the request names
/// may not.
fn test_config(root: &CStr, path: &CStr) -> Result<TestConfig, Reply> {
    let config = if path.is_empty() {
        TestConfig::load(&below(root, c".codebase-memory.json"), true)
    } else {
        TestConfig::load(&below(root, path), false)
    };
    config.ok_or_else(|| {
        refuse(
            c"config_invalid: could not read a valid project test configuration",
        )
    })
}

/// The arguments that decide the answer. A cursor continues only the same
/// ones.
struct Query<'a> {
    project: &'a CStr,
    base: &'a CStr,
    want_symbols: bool,
    direction: &'a CStr,
    depth: c_int,
    walk: Option<&'a Walk>,
    seeds: &'a SeedRequest,
    config: Option<&'a TestConfig>,
}

impl Query<'_> {
    /// Arguments that are not given add nothing, so that new ones leave the
    /// cursors of old requests alone.
    fn hash(&self) -> QueryHash {
        let mut hash = QueryHash::new();
        hash.add(self.project.to_bytes());
        hash.add(b"|");
        hash.add(self.base.to_bytes());
        hash.add(if self.want_symbols {
            b"|impact|"
        } else {
            b"|files|"
        });
        hash.add(self.direction.to_bytes());
        hash.add(format!("|{}", self.depth).as_bytes());
        if let Some(walk) = self.walk {
            hash.add(if walk.fixpoint {
                b"|walk:fixpoint"
            } else {
                b"|walk:bounded"
            });
            hash.add(if walk.via { b"|via" } else { b"|novia" });
            for name in &walk.types {
                hash.add(b"|");
                hash.add(name.to_bytes());
            }
        }
        if self.seeds.list {
            hash.add(b"|seeds:list");
        }
        if let Some(config) = self.config {
            hash.add(b"|seed_filter:product|test-config:");
            hash.add(config.digest().to_bytes());
        }
        hash
    }
}

/// Replace the offset of `page` by the one in its cursor.
fn follow(
    cursors: &Cursors<'_>,
    name: &str,
    stream: char,
    page: &mut Page,
) -> Result<(), CString> {
    if page.cursor.is_empty() {
        return Ok(());
    }
    if page.offset != 0 {
        return Err(bounded(
            format!("cursor_params_mismatch: {name}_cursor cannot be combined with a nonzero {name}_offset").into(),
            MAX_MESSAGE,
        ));
    }
    page.offset = cursors.decode(stream, &page.cursor)?;
    Ok(())
}

/// Scope "tests": which tests the change needs. The answer comes from a graph
/// of exactly the HEAD commit that is built for this request. Missing evidence
/// is an answer that runs every test and names the reason, not an error.
fn test_impact(
    arguments: &Arguments<'_>,
    root: &CStr,
    base: &CStr,
) -> Result<Reply, Reply> {
    let seeds =
        SeedRequest::parse(arguments).map_err(|message| refuse(&message))?;
    let config = (!seeds.config_path.is_empty()).then(|| {
        bounded(below(root, &seeds.config_path).into_bytes(), MAX_PATH)
    });
    native::test_impact(root, base, config.as_deref())
        .map(|json| Reply::text(&json))
        .map_err(|message| refuse(&message))
}
