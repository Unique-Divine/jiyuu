//! Changes that a repair refuses, because they can reach files that the
//! repair does not read again. The index is then built in full. Each rule
//! gives the reason, or `None` if the repair can go on.

use crate::delta_rows::Text;
use crate::purge_folders::folders;
use rusqlite::{Connection, Result};
use std::collections::HashSet;
use std::ffi::CStr;

/// What a rule asks about the project on disk. `Text` is a path below the
/// project unless the variant says otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(C)]
pub(crate) enum Ask {
    /// The file exists.
    Exists,
    /// The folder is the chart of a `werf.yaml`.
    WerfChart,
    /// The path, counted from its chart, names a values file.
    HelmValues,
    /// The bare name is one of a kustomization.
    Kustomization,
    /// The folder of this `.env` has a compose file, or cannot be named.
    ComposeBeside,
    /// The text of the file is a Kubernetes manifest.
    Manifest,
    /// The top level of the file is a list, as in Ansible tasks.
    TaskList,
    /// The path names a GraphQL file.
    GraphqlFile,
    /// The path names a Go file.
    GoFile,
    /// The path names a gqlgen config.
    GqlgenConfig,
    /// The text of the GraphQL file defines schema, not only operations.
    Schema,
    /// The text of the Go file has a method.
    Method,
    /// The text of the Go file has a method of a type named `...Resolver`.
    ResolverMethod,
}

pub(crate) type Disk<'a> = &'a dyn Fn(Ask, &[u8]) -> bool;
type Reason = Option<&'static CStr>;

/// Kubernetes edges come from a whole bundle or chart, and the repair runs
/// that pass over its own files only. The first `changed` paths are changed
/// or new files, and the others are deleted.
pub(crate) fn kubernetes(
    db: Option<&Connection>,
    project: &[u8],
    disk: Disk,
    paths: &[&[u8]],
    changed: usize,
) -> Reason {
    paths.iter().enumerate().find_map(|(at, path)| {
        let base = base(path);
        if disk(Ask::Kustomization, base) || base == b"Kustomization" {
            return Some(c"k8s_bundle_input_changed");
        }
        if let b"Chart.yaml" | b"Chart.yml" | b"werf.yaml" | b"werf.yml" = base {
            return Some(c"helm_chart_changed");
        }
        if let Some(in_chart) = in_chart(disk, path) {
            if disk(Ask::HelmValues, in_chart) {
                return Some(c"helm_values_changed");
            }
            if in_chart.starts_with(b"templates/") {
                return Some(c"helm_template_changed");
            }
        }
        if base == b".env" && disk(Ask::ComposeBeside, path) {
            return Some(c"compose_env_changed");
        }
        // An error here comes up again in the next query.
        if holds(db, RELEASE_VALUES, project, path) == Some(true) {
            return Some(c"helm_release_values_changed");
        }
        match holds(db, RESOURCE, project, path) {
            None => return Some(c"k8s_lookup_failed"),
            Some(true) => return Some(c"k8s_manifest_changed"),
            Some(false) => {}
        }
        (at < changed && is_yaml(path) && disk(Ask::Manifest, path))
            .then_some(c"k8s_manifest_changed")
    })
}

/// The files of a Terraform module resolve each other's names.
pub(crate) fn terraform(paths: &[&[u8]]) -> Reason {
    let input = |path: &&[u8]| {
        [&b".tf"[..], b".tofu", b".tfvars", b".hcl"]
            .iter()
            .any(|end| path.ends_with(end))
    };
    paths
        .iter()
        .any(input)
        .then_some(c"terraform_input_changed")
}

/// Ansible tasks call handlers and read lists in other files of their role,
/// and another file can decide whether a file is Ansible at all.
pub(crate) fn ansible(
    db: Option<&Connection>,
    project: &[u8],
    disk: Disk,
    paths: &[&[u8]],
    changed: usize,
) -> Reason {
    paths.iter().enumerate().find_map(|(at, path)| {
        if is_role_vars(path) {
            return Some(c"ansible_role_vars_changed");
        }
        match holds(db, ANSIBLE_TASKS, project, path) {
            None => return Some(c"ansible_lookup_failed"),
            Some(true) => return Some(c"ansible_tasks_changed"),
            Some(false) => {}
        }
        (at < changed && is_yaml(path) && disk(Ask::TaskList, path))
            .then_some(c"ansible_content_changed")
    })
}

/// A file with Ansible tasks that the repair would read again without the
/// files that its edges come from.
pub(crate) fn ansible_dependent(
    db: Option<&Connection>,
    project: &[u8],
    paths: &[&[u8]],
) -> Reason {
    paths
        .iter()
        .find_map(|path| match holds(db, ANSIBLE_TASKS, project, path) {
            None => Some(c"ansible_lookup_failed"),
            Some(true) => Some(c"ansible_dependent"),
            Some(false) => None,
        })
}

/// An image lists its files with the ignore rules of its folder, and only a
/// full build reads its `COPY` lines again. An image copies whole folders, so
/// a new file beside one of its files may enter it. `in_image` tells whether an
/// image has one of the files.
pub(crate) fn image(
    in_image: &dyn Fn(&[&[u8]]) -> Option<bool>,
    paths: &[&[u8]],
    changed: usize,
    stored: &[&[u8]],
) -> Reason {
    let refuse = |files: &[&[u8]], reason| match files {
        [] => None,
        _ => match in_image(files) {
            None => Some(c"image_lookup_failed"),
            Some(true) => Some(reason),
            Some(false) => None,
        },
    };
    let (changed, deleted) = paths.split_at(changed);
    let known: HashSet<_> = stored.iter().collect();
    let new = changed.iter().filter(|path| !known.contains(path));
    let tops: HashSet<_> = new.map(|path| top(path)).collect();
    tops.into_iter()
        .find_map(|near| {
            let files: Vec<_> = stored
                .iter()
                .copied()
                .filter(|path| top(path).is_none_or(|top| near == Some(top)))
                .collect();
            refuse(&files, c"image_file_added")
        })
        .or_else(|| {
            let is_ignore = |path: &&[u8]| path.ends_with(b".dockerignore");
            paths
                .iter()
                .any(is_ignore)
                .then_some(c"dockerignore_changed")
        })
        .or_else(|| refuse(deleted, c"image_file_deleted"))
}

/// The first folder of a path, or `None` for a file at the root.
fn top(path: &[u8]) -> Option<&[u8]> {
    path.iter().position(|&b| b == b'/').map(|end| &path[..end])
}

/// GraphQL routes and their handlers come from the whole schema, its gqlgen
/// config and the resolver packages, in a pass that a repair does not run.
/// `package` reads the resolver folder, with its last `/`, from a config.
pub(crate) fn graphql(
    db: Option<&Connection>,
    project: &[u8],
    disk: Disk,
    package: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
    paths: &[&[u8]],
    stored: &[&[u8]],
    files: &[&[u8]],
) -> Reason {
    let holds = |sql, path: &[u8]| holds(db, sql, project, path);
    let refuse = |found, reason| match found {
        None => Some(c"graphql_store_error"),
        Some(true) => Some(reason),
        Some(false) => None,
    };
    let is_graphql = |path: &[u8]| disk(Ask::GraphqlFile, path);
    let schema = paths
        .iter()
        .filter(|path| is_graphql(path))
        .find_map(|path| {
            let schema =
                holds(SCHEMA, path).map(|had| had || disk(Ask::Schema, path));
            refuse(schema, c"graphql_schema_changed")
        });
    if schema.is_some() {
        return schema;
    }
    let is_config = |path: &[u8]| disk(Ask::GqlgenConfig, path);
    let is_go = |path: &[u8]| disk(Ask::GoFile, path);
    if !paths.iter().any(|path| is_go(path) || is_config(path)) {
        return None;
    }
    // Without schema there are no routes to lose.
    let has_schema = stored
        .iter()
        .filter(|path| is_graphql(path))
        .map(|path| holds(SCHEMA, path))
        .find(|found| *found != Some(false));
    match has_schema {
        None => return None,
        Some(None) => return Some(c"graphql_store_error"),
        Some(_) => {}
    }
    let packages: HashSet<Vec<u8>> = stored
        .iter()
        .chain(files)
        .filter_map(|path| {
            if is_marker(path) || base(path) == b"resolver.go" {
                Some(folder(path).to_vec())
            } else if is_config(path) {
                package(path)
            } else {
                None
            }
        })
        .collect();
    paths.iter().find_map(|path| {
        if is_config(path) {
            return Some(c"graphql_config_changed");
        }
        if !is_go(path) || !packages.contains(folder(path)) {
            return None;
        }
        // Any method makes the package of a marker file a resolver package.
        let marker = is_marker(base(path)) || base(path) == b"resolver.go";
        let (sql, text) = if marker {
            (METHOD, Ask::Method)
        } else {
            (RESOLVER_METHOD, Ask::ResolverMethod)
        };
        let decides = holds(sql, path).map(|had| had || disk(text, path));
        refuse(decides, c"graphql_resolver_changed")
    })
}

/// A file that gqlgen writes resolvers to.
fn is_marker(path: &[u8]) -> bool {
    let end = b".resolvers.go";
    path.len() > end.len() && path.ends_with(end)
}

/// The folder of a file with its last `/`, or nothing at the top.
fn folder(path: &[u8]) -> &[u8] {
    &path[..path.len() - base(path).len()]
}

/// A values file of a release: a kustomization or a Terraform release
/// imports it.
const RELEASE_VALUES: &str = "SELECT EXISTS(SELECT 1 FROM nodes n \
     JOIN edges e ON e.target_id = n.id AND e.type = 'IMPORTS' \
     WHERE n.project = ?1 AND n.file_path = ?2 \
     AND (instr(e.properties, '\"local_name\":\"valuesFile\"') \
          OR instr(e.properties, '\"local_name\":\"values\"')))";
/// A compose service is a Resource too, but no bundle reaches past its file.
const RESOURCE: &str = "SELECT EXISTS(SELECT 1 FROM nodes \
     WHERE project = ?1 AND file_path = ?2 AND label = 'Resource' \
     AND NOT instr(coalesce(properties, ''), '\"ecosystem\":\"compose\"'))";
const ANSIBLE_TASKS: &str = "SELECT EXISTS(SELECT 1 FROM nodes \
     WHERE project = ?1 AND file_path = ?2 AND label = 'Function' \
     AND instr(properties, '\"source\":\"ansible\"'))";
/// What the pass for GraphQL routes reads from a schema file.
const SCHEMA: &str = "SELECT EXISTS(SELECT 1 FROM nodes \
     WHERE project = ?1 AND file_path = ?2 AND (label IN ('Class', 'Field') \
     OR (label = 'Module' AND instr(properties, '\"graphql_schema_'))))";
const METHOD: &str = "SELECT EXISTS(SELECT 1 FROM nodes \
     WHERE project = ?1 AND file_path = ?2 AND label = 'Method')";
const RESOLVER_METHOD: &str = "SELECT EXISTS(SELECT 1 FROM nodes \
     WHERE project = ?1 AND file_path = ?2 AND label = 'Method' \
     AND instr(qualified_name, 'Resolver.'))";

/// `None` after an error of the index.
pub(crate) fn holds(
    db: Option<&Connection>,
    sql: &str,
    project: &[u8],
    path: &[u8],
) -> Option<bool> {
    let ask = |db: &Connection| -> Result<bool> {
        db.prepare_cached(sql)?
            .query_row([Text(project), Text(path)], |row| row.get(0))
    };
    ask(db?).ok()
}

/// `path` as seen from the nearest chart around it.
fn in_chart<'a>(disk: Disk, path: &'a [u8]) -> Option<&'a [u8]> {
    let mut folder = parent(path);
    loop {
        let chart = |name: &[u8]| match folder {
            b"" => name.to_vec(),
            _ => [folder, b"/", name].concat(),
        };
        if disk(Ask::Exists, &chart(b"Chart.yaml"))
            || disk(Ask::Exists, &chart(b"Chart.yml"))
            || !folder.is_empty() && disk(Ask::WerfChart, folder)
        {
            let skip = if folder.is_empty() {
                0
            } else {
                folder.len() + 1
            };
            return Some(&path[skip..]);
        }
        if folder.is_empty() {
            return None;
        }
        folder = parent(folder);
    }
}

/// `main.yml` in `defaults` or `vars` of a role, below a folder `roles`.
fn is_role_vars(path: &[u8]) -> bool {
    let tails: [&[u8]; 4] = [
        b"/defaults/main.yml",
        b"/defaults/main.yaml",
        b"/vars/main.yml",
        b"/vars/main.yaml",
    ];
    let Some(role) = tails.iter().find_map(|tail| path.strip_suffix(*tail))
    else {
        return false;
    };
    let roles = b"roles/";
    (0..role.len()).any(|at| {
        (at == 0 || role[at - 1] == b'/')
            && role[at..].starts_with(roles)
            && role.len() > at + roles.len()
    })
}

fn is_yaml(path: &[u8]) -> bool {
    path.ends_with(b".yaml") || path.ends_with(b".yml")
}

fn base(path: &[u8]) -> &[u8] {
    path.rsplit(|&byte| byte == b'/').next().unwrap_or(path)
}

fn parent(path: &[u8]) -> &[u8] {
    let end = path.iter().rposition(|&byte| byte == b'/');
    &path[..end.unwrap_or(0)]
}

/// Gives the qualified name of a path, or `None` without memory.
type Name<'a> = &'a dyn Fn(&[u8]) -> Option<Vec<u8>>;

/// `shop.py` and the folder `shop` share a qualified name, and the nodes of
/// both are marked for it. A file that comes or goes can change the mark of a
/// file that the repair does not read.
///
/// `files` tells for each file whether its folder is its module, as in Java
/// and Go. The first `deleted` paths of `touched` are gone, the others new.
pub(crate) fn stem_marks<'a>(
    files: impl Iterator<Item = (&'a [u8], bool)>,
    touched: &[&'a [u8]],
    deleted: usize,
    module: Name,
    folder: Name,
) -> Reason {
    if touched.is_empty() {
        return None;
    }
    let gone = touched[..deleted].iter().map(|path| (*path, false));
    let (mut marked, mut stems) = (HashSet::new(), HashSet::new());
    let mut seen = HashSet::new();
    for (path, folder_is_module) in files.chain(gone) {
        if !folder_is_module {
            stems.extend(module(path));
        }
        // From the inside out: the folders around a known one are known.
        let mut around: Vec<_> = folders(path).collect();
        while let Some(inner) = around.pop().filter(|at| seen.insert(*at)) {
            marked.extend(folder(inner));
        }
    }
    touched
        .iter()
        .any(|path| {
            module(path).is_some_and(|name| marked.contains(&name))
                || folders(path)
                    .filter_map(folder)
                    .any(|name| stems.contains(&name))
        })
        .then_some(c"stem_mark_changed")
}

#[cfg(feature = "native-engine-abi")]
pub(crate) use ffi::module_name;

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use crate::closure_plan::FileHash;
    use crate::delta_reads::any_image_files;
    use crate::delta_rows_ffi::{Store, bytes, connection, list};
    use crate::envjoin::props_hold;
    use crate::gqlgen_config::load;
    use crate::name_users::list as rows;
    use crate::project_disk::ProjectDisk;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::ptr::null;

    fn reason(found: super::Reason) -> *const c_char {
        found.map_or(null(), CStr::as_ptr)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_refuse_kubernetes(
        store: Store,
        project: *const c_char,
        repo: *const c_char,
        paths: *const *const c_char,
        changed: c_int,
        count: c_int,
    ) -> *const c_char {
        // SAFETY: C lends the store and the texts for this call.
        unsafe {
            let db = connection(store);
            let disk = ProjectDisk::new(bytes(repo));
            reason(super::kubernetes(
                db.as_ref(),
                bytes(project),
                &|what, text| disk.ask(what, text),
                &list(paths, count.max(0) as usize),
                changed.max(0) as usize,
            ))
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_refuse_image(
        store: Store,
        project: *const c_char,
        paths: *const *const c_char,
        changed: c_int,
        count: c_int,
        stored: *const FileHash,
        stored_count: c_int,
    ) -> *const c_char {
        // SAFETY: As for Kubernetes.
        unsafe {
            let db = connection(store);
            let in_image = |files: &[&[u8]]| {
                any_image_files(db.as_ref()?, bytes(project), |image| {
                    files.iter().any(|path| props_hold(image, path))
                })
                .ok()
            };
            let stored: Vec<_> = rows(stored, stored_count)
                .iter()
                .map(|row| bytes(row.path))
                .collect();
            reason(super::image(
                &in_image,
                &list(paths, count.max(0) as usize),
                changed.max(0) as usize,
                &stored,
            ))
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_refuse_terraform(
        paths: *const *const c_char,
        count: c_int,
    ) -> *const c_char {
        // SAFETY: C lends the paths for this call.
        let paths = unsafe { list(paths, count.max(0) as usize) };
        reason(super::terraform(&paths))
    }

    #[unsafe(no_mangle)]
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn cbm_rust_refuse_graphql(
        store: Store,
        project: *const c_char,
        repo: *const c_char,
        paths: *const *const c_char,
        count: c_int,
        known: *const *const c_char,
        stored_count: c_int,
        file_count: c_int,
    ) -> *const c_char {
        let (stored, files) =
            (stored_count.max(0) as usize, file_count.max(0) as usize);
        // SAFETY: C lends the store and the texts for this
        // call. The stored paths come before those of the files.
        unsafe {
            let db = connection(store);
            let disk = ProjectDisk::new(bytes(repo));
            let known = list(known, stored + files);
            let (stored, files) = known.split_at(stored);
            let package = |config: &[u8]| load(&disk, config)?.resolver_folder;
            reason(super::graphql(
                db.as_ref(),
                bytes(project),
                &|what, text| disk.ask(what, text),
                &package,
                &list(paths, count.max(0) as usize),
                stored,
                files,
            ))
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_refuse_ansible(
        store: Store,
        project: *const c_char,
        repo: *const c_char,
        paths: *const *const c_char,
        changed: c_int,
        count: c_int,
    ) -> *const c_char {
        // SAFETY: As for Kubernetes.
        unsafe {
            let db = connection(store);
            let disk = ProjectDisk::new(bytes(repo));
            reason(super::ansible(
                db.as_ref(),
                bytes(project),
                &|what, text| disk.ask(what, text),
                &list(paths, count.max(0) as usize),
                changed.max(0) as usize,
            ))
        }
    }

    unsafe extern "C" {
        /// The name that the parsers give the module of a file.
        fn cbm_pipeline_parsed_module(
            project: *const c_char,
            path: *const c_char,
        ) -> *mut c_char;
        fn cbm_pipeline_fqn_module(
            project: *const c_char,
            path: *const c_char,
        ) -> *mut c_char;
        fn cbm_pipeline_fqn_folder(
            project: *const c_char,
            path: *const c_char,
        ) -> *mut c_char;
        fn free(block: *mut c_void);
    }

    type NameC =
        unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_char;

    fn name(of: NameC, project: *const c_char, path: &[u8]) -> Option<Vec<u8>> {
        let path = CString::new(path).expect("the text comes from C");
        // SAFETY: both texts are terminated, and the result is ours.
        unsafe {
            let found = of(project, path.as_ptr());
            let name = (!found.is_null()).then(|| bytes(found).to_vec());
            free(found.cast());
            name
        }
    }

    /// The qualified name of a file. `project` is terminated.
    pub(crate) fn module_name(
        project: *const c_char,
        path: &[u8],
    ) -> Option<Vec<u8>> {
        name(cbm_pipeline_fqn_module, project, path)
    }

    /// The path of a file, and whether its folder is its module.
    type FileC =
        unsafe extern "C" fn(*const c_void, c_int, *mut bool) -> *const c_char;

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_refuse_stem_marks(
        project: *const c_char,
        data: *const c_void,
        file: FileC,
        file_count: c_int,
        touched: *const *const c_char,
        deleted: c_int,
        count: c_int,
    ) -> *const c_char {
        let files = (0..file_count).map(|at| {
            let mut folder_is_module = false;
            // SAFETY: C lends the path for the outer call.
            let path = unsafe { bytes(file(data, at, &mut folder_is_module)) };
            (path, folder_is_module)
        });
        // SAFETY: C lends the paths for this call.
        let touched = unsafe { list(touched, count.max(0) as usize) };
        reason(super::stem_marks(
            files,
            &touched,
            deleted.max(0) as usize,
            &|path| name(cbm_pipeline_parsed_module, project, path),
            &|path| name(cbm_pipeline_fqn_folder, project, path),
        ))
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_refuse_ansible_dependent(
        store: Store,
        project: *const c_char,
        paths: *const *const c_char,
        count: c_int,
    ) -> *const c_char {
        // SAFETY: C lends the store and the texts for this call.
        unsafe {
            let db = connection(store);
            let paths = list(paths, count.max(0) as usize);
            reason(super::ansible_dependent(
                db.as_ref(),
                bytes(project),
                &paths,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE nodes(id INTEGER PRIMARY KEY, project, label, file_path, properties);
            CREATE TABLE edges(target_id, type, properties);
            INSERT INTO nodes VALUES
              (1, 'p', 'Resource', 'deploy', NULL),
              (2, 'p', 'Resource', 'compose', '{"ecosystem":"compose"}'),
              (3, 'p', 'Function', 'site', '{"source":"ansible"}'),
              (4, 'p', 'Function', 'code', NULL),
              (5, 'p', 'File', 'prod', '{}'),
              (6, 'p', 'File', 'plain', '{}'),
              (7, 'far', 'Resource', 'other', '{}');
            INSERT INTO edges VALUES
              (5, 'IMPORTS', '{"local_name":"valuesFile"}'),
              (6, 'IMPORTS', '{"local_name":"valuesOther"}'),
              (6, 'CALLS', '{"local_name":"values"}');"#,
        )
        .unwrap();
        db
    }

    /// The reason for one path. `yes` lists the answers that are true.
    fn cluster(path: &str, changed: usize, yes: &[(Ask, &str)]) -> Reason {
        let disk = |ask, text: &[u8]| {
            yes.iter()
                .any(|&(what, of)| what == ask && of.as_bytes() == text)
        };
        kubernetes(Some(&index()), b"p", &disk, &[path.as_bytes()], changed)
    }

    #[test]
    fn a_file_that_may_enter_or_leave_an_image_is_refused() {
        let stored: &[&[u8]] = &[b"app/main.py", b"web/x.js", b"run.sh"];
        let reason = |files: &'static [&[u8]], paths: &[&[u8]], changed| {
            let held = |near: &[&[u8]]| near.iter().any(|f| files.contains(f));
            image(&|near| Some(held(near)), paths, changed, stored)
        };
        let app: &[&[u8]] = &[b"app/main.py"];
        assert_eq!(reason(app, &[b"app/new.py"], 1), Some(c"image_file_added"));
        assert_eq!(reason(app, &[b"app/main.py"], 1), None);
        assert_eq!(reason(app, &[b"web/new.js"], 1), None);
        assert_eq!(reason(app, &[b"new.py"], 1), None);
        // A file at the root may belong to an image with any folder.
        assert_eq!(
            reason(&[b"run.sh"], &[b"web/new.js"], 1),
            Some(c"image_file_added")
        );
        assert_eq!(
            reason(app, &[b"app/main.py"], 0),
            Some(c"image_file_deleted")
        );
        assert_eq!(reason(app, &[b"web/x.js"], 0), None);
        assert_eq!(
            reason(&[], &[b"app/x.dockerignore"], 0),
            Some(c"dockerignore_changed")
        );
        let broken = image(&|_| None, &[b"run.sh"], 0, stored);
        assert_eq!(broken, Some(c"image_lookup_failed"));
        assert_eq!(image(&|_| None, &[b"run.sh"], 1, stored), None);
    }

    #[test]
    fn a_file_of_a_chart_or_bundle_is_refused() {
        let chart = (Ask::Exists, "a/Chart.yml");
        let werf = (Ask::WerfChart, "a/.helm");
        for (path, yes, reason) in [
            ("a/Kustomization", &[][..], c"k8s_bundle_input_changed"),
            (
                "a/k.yaml",
                &[(Ask::Kustomization, "k.yaml")],
                c"k8s_bundle_input_changed",
            ),
            ("a/Chart.yaml", &[], c"helm_chart_changed"),
            ("werf.yml", &[], c"helm_chart_changed"),
            (
                "a/v.yaml",
                &[chart, (Ask::HelmValues, "v.yaml")],
                c"helm_values_changed",
            ),
            ("a/templates/b/x.txt", &[chart], c"helm_template_changed"),
            (
                "templates/x",
                &[(Ask::Exists, "Chart.yaml")],
                c"helm_template_changed",
            ),
            ("a/.helm/templates/x", &[werf], c"helm_template_changed"),
            (
                "a/.env",
                &[(Ask::ComposeBeside, "a/.env")],
                c"compose_env_changed",
            ),
            ("prod", &[], c"helm_release_values_changed"),
            ("deploy", &[], c"k8s_manifest_changed"),
            (
                "m.yml",
                &[(Ask::Manifest, "m.yml")],
                c"k8s_manifest_changed",
            ),
        ] {
            assert_eq!(cluster(path, 1, yes), Some(reason), "{path}");
        }
    }

    #[test]
    fn a_file_that_no_bundle_reads_is_repaired() {
        for path in [
            "compose",
            "plain",
            "other",
            "a/templates/x",
            "a/.env",
            "m.yml",
        ] {
            assert_eq!(cluster(path, 1, &[]), None, "{path}");
        }
        // The text of a deleted file is not read.
        assert_eq!(cluster("m.yml", 0, &[(Ask::Manifest, "m.yml")]), None);
        assert_eq!(cluster("m.txt", 1, &[(Ask::Manifest, "m.txt")]), None);
        // The nearest chart decides.
        let charts = [
            (Ask::Exists, "Chart.yaml"),
            (Ask::Exists, "templates/b/Chart.yaml"),
        ];
        assert_eq!(cluster("templates/b/x", 1, &charts), None);
    }

    #[test]
    fn a_terraform_file_is_refused() {
        for path in ["a/b.tf", "b.tofu", "x.tfvars", "a.b/.hcl"] {
            let reason = terraform(&[b"a.py", path.as_bytes()]);
            assert_eq!(reason, Some(c"terraform_input_changed"), "{path}");
        }
        assert_eq!(terraform(&[b"a.tf/b", b"tf", b"a.tfx"]), None);
    }

    #[test]
    fn ansible_tasks_and_the_lists_of_a_role_are_refused() {
        let db = index();
        let run = |path: &str, changed| {
            let list =
                |ask: Ask, text: &[u8]| ask == Ask::TaskList && text == b"t.yml";
            ansible(Some(&db), b"p", &list, &[path.as_bytes()], changed)
        };
        for path in [
            "roles/web/vars/main.yml",
            "x/roles/web/a/defaults/main.yaml",
        ] {
            assert_eq!(
                run(path, 0),
                Some(c"ansible_role_vars_changed"),
                "{path}"
            );
        }
        for path in [
            "roles/vars/main.yml",
            "myroles/web/vars/main.yml",
            "code",
            "t.yaml",
        ] {
            assert_eq!(run(path, 1), None, "{path}");
        }
        assert_eq!(run("site", 0), Some(c"ansible_tasks_changed"));
        assert_eq!(run("t.yml", 1), Some(c"ansible_content_changed"));
        assert_eq!(run("t.yml", 0), None);
        let dependent =
            |path| ansible_dependent(Some(&db), b"p", &[b"code", path]);
        assert_eq!(dependent(b"site"), Some(c"ansible_dependent"));
        assert_eq!(dependent(b"plain"), None);
    }

    #[test]
    fn what_decides_graphql_routes_is_refused() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE nodes(project, label, qualified_name, file_path, properties);
            INSERT INTO nodes VALUES
              ('p', 'Class', 'p.User', 'api/user.graphql', '{}'),
              ('p', 'Module', 'p.ops', 'web/ops.graphql', '{"x":1}'),
              ('p', 'Method', 'p.api.queryResolver.User', 'api/user.go', '{}'),
              ('p', 'Method', 'p.api.cache.Get', 'api/cache.go', '{}'),
              ('p', 'Method', 'p.api.cache.Get', 'api/resolver.go', '{}');"#,
        )
        .unwrap();
        let disk = |ask, path: &[u8]| match ask {
            Ask::GraphqlFile => path.ends_with(b".graphql"),
            Ask::GoFile => path.ends_with(b".go"),
            Ask::GqlgenConfig => path.ends_with(b"gqlgen.yml"),
            Ask::Schema => path == b"api/new.graphql",
            Ask::ResolverMethod => path == b"gen/new.go",
            _ => false,
        };
        let package = |_: &[u8]| Some(b"gen/".to_vec());
        let stored: [&[u8]; 3] =
            [b"web/ops.graphql", b"api/user.graphql", b"api/resolver.go"];
        let run = |path: &str, stored: &[&[u8]]| {
            let files: [&[u8]; 1] = [b"gqlgen.yml"];
            let paths = [path.as_bytes()];
            graphql(Some(&db), b"p", &disk, &package, &paths, stored, &files)
        };
        for (path, reason) in [
            ("api/user.graphql", c"graphql_schema_changed"),
            ("api/new.graphql", c"graphql_schema_changed"),
            ("gqlgen.yml", c"graphql_config_changed"),
            ("api/user.go", c"graphql_resolver_changed"),
            ("api/resolver.go", c"graphql_resolver_changed"),
            ("gen/new.go", c"graphql_resolver_changed"),
        ] {
            assert_eq!(run(path, &stored), Some(reason), "{path}");
        }
        for path in ["web/ops.graphql", "api/cache.go", "web/user.go", "a.py"] {
            assert_eq!(run(path, &stored), None, "{path}");
        }
        // The project has no schema.
        assert_eq!(run("api/user.go", &stored[..1]), None);
    }

    #[test]
    fn a_file_named_like_a_folder_is_refused() {
        let folder = |path: &[u8]| Some(path.to_vec());
        let module = |path: &[u8]| {
            Some(path.split(|&b| b == b'.').next().unwrap().to_vec())
        };
        let refused = |touched: &[&'static str], deleted| {
            let files = ["a.py", "b/c/x.py", "d.go", "new/y.py", "d/z.py"];
            let files =
                files.map(|path| (path.as_bytes(), path.ends_with(".go")));
            let touched: Vec<_> =
                touched.iter().map(|path| path.as_bytes()).collect();
            let files = files.into_iter();
            stem_marks(files, &touched, deleted, &module, &folder).is_some()
        };
        assert!(!refused(&[], 0));
        assert!(refused(&["a/x.py"], 0), "the folder of a stem");
        assert!(refused(&["b/c.py"], 1), "the stem of an inner folder");
        assert!(!refused(&["new/y.py"], 0));
        assert!(!refused(&["d/z.py"], 0), "a Go file is no module");
        assert!(refused(&["d.go", "d/z.py"], 1), "a Go file that is gone");
    }

    #[test]
    fn an_index_that_cannot_be_read_is_refused() {
        let no = |_, _: &[u8]| false;
        let empty = Connection::open_in_memory().unwrap();
        for db in [None, Some(&empty)] {
            assert_eq!(
                kubernetes(db, b"p", &no, &[b"a"], 1),
                Some(c"k8s_lookup_failed")
            );
            assert_eq!(
                ansible(db, b"p", &no, &[b"a"], 1),
                Some(c"ansible_lookup_failed")
            );
            let is_graphql = |ask: Ask, _: &[u8]| ask == Ask::GraphqlFile;
            let found =
                graphql(db, b"p", &is_graphql, &|_| None, &[b"a"], &[], &[]);
            assert_eq!(found, Some(c"graphql_store_error"));
            assert_eq!(
                ansible_dependent(db, b"p", &[b"a"]),
                Some(c"ansible_lookup_failed")
            );
        }
    }
}
