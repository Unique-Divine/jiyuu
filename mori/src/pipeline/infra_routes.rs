//! Which URLs in configuration files are routes that the service itself serves,
//! such as the endpoint of a push subscription. All other URLs there refer to
//! something else, and some files hold secrets.

use crate::delta_rows::Text;
use crate::repair_refusals::holds;
use rusqlite::{Connection, Result};
use std::collections::HashSet;

/// The keys that name such an endpoint, without case, `_` and `-`.
const ENDPOINT_KEYS: [&[u8]; 6] = [
    b"pushendpoint",
    b"posturl",
    b"callback",
    b"callbackurl",
    b"webhook",
    b"webhookurl",
];

/// Configuration of the tools for development. Their URLs are repositories,
/// actions and registries. The whole name of the file decides.
const TOOLING: [&[u8]; 15] = [
    b".pre-commit-config.yaml",
    b".pre-commit-hooks.yaml",
    b".gitlab-ci.yml",
    b".travis.yml",
    b"azure-pipelines.yml",
    b"appveyor.yml",
    b"bitbucket-pipelines.yml",
    b".readthedocs.yaml",
    b".readthedocs.yml",
    b"codecov.yml",
    b".codecov.yml",
    b".goreleaser.yaml",
    b".goreleaser.yml",
    b".golangci.yml",
    b".golangci.yaml",
];

fn contains(text: &[u8], part: &[u8]) -> bool {
    text.windows(part.len()).any(|window| window == part)
}

fn base(path: &[u8]) -> &[u8] {
    path.rsplit(|&b| b == b'/').next().unwrap_or(path)
}

/// A file that assigns values, where deployments keep their secrets.
fn is_values_file(path: &[u8]) -> bool {
    let base = base(path);
    let suffixes: [&[u8]; 3] = [b".tfvars", b".tfvars.json", b".env"];
    suffixes.iter().any(|suffix| base.ends_with(suffix))
        || base.starts_with(b".env.")
}

/// Whether the URLs of this file can be routes.
fn is_route_file(path: &[u8]) -> bool {
    let kinds: [&[u8]; 5] = [b".yaml", b".yml", b".tf", b".hcl", b".toml"];
    let tooling: [&[u8]; 3] = [b".github/", b".gitlab/", b".circleci/"];
    kinds.iter().any(|kind| contains(path, kind))
        && !tooling.iter().any(|folder| contains(path, folder))
        && !TOOLING.contains(&base(path))
        && !is_values_file(path)
}

/// A word as the endpoint keys are compared.
fn plain(text: &[u8]) -> Vec<u8> {
    text.iter()
        .filter(|b| !matches!(b, b'_' | b'-'))
        .map(u8::to_ascii_lowercase)
        .collect()
}

/// Whether the URL under this key is only a reference or a part of a command.
/// The caller also refuses values that look like a secret.
fn is_denied(value: &[u8], key_path: &[u8]) -> bool {
    let mut keys = key_path.split(|&b| b == b'.');
    let first = keys.next().unwrap_or_default();
    let last = keys.next_back().unwrap_or(first);
    // The payload of a manifest holds configuration, and a Secret its values.
    let is_payload = matches!(first, b"data" | b"stringData" | b"binaryData");
    value.contains(&b' ')
        || is_payload
        || !ENDPOINT_KEYS.contains(&plain(last).as_slice())
}

/// Scheme, host and path of a URL. The user, the query and the fragment can
/// carry credentials and do not belong to the endpoint.
fn route_form(url: &[u8]) -> Vec<u8> {
    let scheme = url.windows(3).position(|part| part == b"://");
    let (scheme, rest) = url.split_at(scheme.map_or(0, |at| at + 3));
    let end = |text: &[u8], stops: &[u8]| {
        let stop = text.iter().position(|b| stops.contains(b));
        stop.unwrap_or(text.len())
    };
    let (host, path) = rest.split_at(end(rest, b"/?#"));
    let user = host.iter().position(|&b| b == b'@');
    let host = &host[user.map_or(0, |at| at + 1)..];
    [scheme, host, &path[..end(path, b"?#")]].concat()
}

/// Whether the text can give a route: it has a URL and an endpoint key. It can
/// say yes without a route, and never no with one.
fn may_declare_route(text: &[u8]) -> bool {
    let words = || {
        let text = plain(text);
        ENDPOINT_KEYS.iter().any(|key| contains(&text, key))
    };
    contains(text, b"://") && words()
}

/// Whether a changed or deleted file made a route or may make one now. A full
/// build makes these routes from the URLs of all configuration files. Only the
/// first `present` paths are on disk.
fn touches_routes(
    db: Option<&Connection>,
    project: &[u8],
    may_declare: &dyn Fn(&[u8]) -> bool,
    paths: &[&[u8]],
    present: usize,
) -> bool {
    let made = "SELECT EXISTS(SELECT 1 FROM nodes WHERE project = ?1 \
         AND file_path = ?2 AND label = 'Route' \
         AND json_extract(properties, '$.source') = 'infra')";
    paths.iter().enumerate().any(|(at, path)| {
        at < present && may_declare(path)
            || holds(db, made, project, path) != Some(false)
    })
}

const PREFIX: &[u8] = b"__route__infra__";

/// A route that the files on disk give now.
struct FreshRoute<'a> {
    name: &'a [u8],
    file: Option<&'a [u8]>,
    has_key: bool,
}

/// Whether the index has other routes than `fresh`. A webhook key and a
/// subscription can name the same URL. The file of the stored route tells whose
/// it is, and within one file the key. A stored route without a key comes from
/// a subscription, whose file may not be among those read.
fn routes_differ(
    db: &Connection,
    project: &[u8],
    fresh: &[FreshRoute],
) -> Result<bool> {
    let mut same = db.prepare(
        "SELECT 1 FROM nodes WHERE project = ?1 AND qualified_name = ?2 \
         AND file_path = ?3 AND (instr(properties, '\"key_path\"') > 0) = ?4",
    )?;
    for route in fresh {
        let file = route.file.map(Text);
        let row = (Text(project), Text(route.name), file, route.has_key);
        if !same.exists(row)? {
            return Ok(true);
        }
    }
    let names: HashSet<_> = fresh.iter().map(|route| route.name).collect();
    let mut stored = db.prepare(
        "SELECT qualified_name FROM nodes WHERE project = ?1 \
         AND label = 'Route' AND qualified_name GLOB '__route__infra__*' \
         AND instr(properties, '\"key_path\"') > 0",
    )?;
    let mut rows = stored.query([Text(project)])?;
    while let Some(row) = rows.next()? {
        if !names.contains(row.get_ref(0)?.as_bytes()?) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::contains;
    use crate::delta_rows_ffi::{Store, bytes, connection, list};
    use crate::graph_buffer::each_node;
    use crate::settings::ffi::path;
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::fs::File;
    use std::io::Read;

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_infra_values_file(rel: *const c_char) -> bool {
        // SAFETY: C lends the text for this call.
        super::is_values_file(unsafe { bytes(rel) })
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_infra_route_file(rel: *const c_char) -> bool {
        // SAFETY: C lends the text for this call.
        super::is_route_file(unsafe { bytes(rel) })
    }

    /// `key_path` can be null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_infra_url_denied(
        value: *const c_char,
        key_path: *const c_char,
    ) -> bool {
        // SAFETY: C lends both texts for this call.
        unsafe { super::is_denied(bytes(value), bytes(key_path)) }
    }

    /// Writes the terminated route, cut to `size`.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_infra_route_form(
        url: *const c_char,
        out: *mut c_char,
        size: usize,
    ) {
        let Some(room) = size.checked_sub(1) else {
            return;
        };
        // SAFETY: C lends the text, and `out` has room for `size` bytes.
        unsafe {
            let route = super::route_form(bytes(url));
            let len = route.len().min(room);
            out.copy_from_nonoverlapping(route.as_ptr().cast(), len);
            *out.add(len) = 0;
        }
    }

    /// A file that cannot be opened may declare one.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_pipeline_may_declare_route(
        repo: *const c_char,
        rel: *const c_char,
    ) -> bool {
        // SAFETY: C lends both texts for this call.
        let (repo, rel) = unsafe { (bytes(repo), bytes(rel)) };
        may_declare(repo, rel)
    }

    fn may_declare(repo: &[u8], rel: &[u8]) -> bool {
        if !super::is_route_file(rel) {
            return false;
        }
        let file = CString::new([repo, b"/", rel].concat())
            .expect("both parts come from C");
        let Some(Ok(mut file)) = path(&file).map(File::open) else {
            return true;
        };
        let mut text = Vec::new();
        // The part before a read error counts.
        let _ = file.read_to_end(&mut text);
        super::may_declare_route(&text)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_touches_infra_routes(
        store: Store,
        project: *const c_char,
        repo: *const c_char,
        paths: *const *const c_char,
        present: c_int,
        count: c_int,
    ) -> bool {
        // SAFETY: C lends the store and the texts for this call.
        unsafe {
            let db = connection(store);
            let repo = bytes(repo);
            super::touches_routes(
                db.as_ref(),
                bytes(project),
                &|path| may_declare(repo, path),
                &list(paths, count.max(0) as usize),
                present.max(0) as usize,
            )
        }
    }

    /// `graph` has the routes that the files on disk give now. An index that
    /// cannot be read may have others.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_infra_routes_differ(
        store: Store,
        project: *const c_char,
        graph: *const c_void,
    ) -> bool {
        // SAFETY: C lends the store, the project and the graph for this call,
        // and nothing changes the graph.
        unsafe {
            let mut fresh = Vec::new();
            each_node(graph, |name, file, properties| {
                let name = bytes(name);
                if name.starts_with(super::PREFIX) {
                    fresh.push(super::FreshRoute {
                        name,
                        file: (!file.is_null()).then(|| bytes(file)),
                        has_key: contains(bytes(properties), b"\"key_path\""),
                    });
                }
            });
            connection(store)
                .and_then(|db| {
                    super::routes_differ(&db, bytes(project), &fresh).ok()
                })
                .unwrap_or(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deployment_files_can_hold_routes() {
        for path in ["deploy/push.yaml", "main.tf", "a/b.hcl", "x.toml.tpl"] {
            assert!(is_route_file(path.as_bytes()), "{path}");
        }
        for path in [
            "main.go",
            ".github/workflows/ci.yml",
            "sub/.travis.yml",
            "prod.tfvars",
            "prod.tfvars.json",
            ".env.yaml",
        ] {
            assert!(!is_route_file(path.as_bytes()), "{path}");
        }
        assert!(is_route_file(b"my.travis.yml"));
        assert!(is_values_file(b"deploy/prod.env"));
        assert!(!is_values_file(b".env/main.tf"));
    }

    #[test]
    fn only_an_endpoint_key_names_a_route() {
        let url = b"https://shop.example/pay";
        for key in ["webhook", "spec.push_endpoint", "a.Callback-URL"] {
            assert!(!is_denied(url, key.as_bytes()), "{key}");
        }
        for key in ["", "url", "webhook.url", "data.webhook", "stringData.x"] {
            assert!(is_denied(url, key.as_bytes()), "{key}");
        }
        assert!(is_denied(b"curl https://shop.example", b"webhook"));
    }

    #[test]
    fn a_route_keeps_no_credentials() {
        for (url, expected) in [
            (
                "https://me:pw@shop.example/pay?t=1#x",
                "https://shop.example/pay",
            ),
            ("https://shop.example?to=a@b", "https://shop.example"),
            ("https://shop.example/a@b", "https://shop.example/a@b"),
            ("shop.example/pay", "shop.example/pay"),
        ] {
            assert_eq!(route_form(url.as_bytes()), expected.as_bytes());
        }
    }

    #[test]
    fn a_text_needs_a_url_and_an_endpoint_key() {
        assert!(may_declare_route(b"Push-Endpoint: https://shop.example"));
        assert!(!may_declare_route(b"url: https://shop.example"));
        assert!(!may_declare_route(b"webhook: shop.example"));
    }

    /// A subscription gave `/bound` in `a.yaml`, and a webhook `/in`.
    fn index() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE nodes(project, label, qualified_name, file_path, properties);
            INSERT INTO nodes VALUES
              ('p', 'Route', '__route__infra__/bound', 'a.yaml', '{"source":"infra"}'),
              ('p', 'Route', '__route__infra__/in', 'b.yaml',
               '{"source":"infra","key_path":"webhook"}'),
              ('p', 'Route', '__route__/x', 'c.py', '{"source":"code"}'),
              ('far', 'Route', '__route__infra__/far', 'd.yaml',
               '{"source":"infra","key_path":"webhook"}');"#,
        )
        .unwrap();
        db
    }

    #[test]
    fn a_file_with_a_route_before_or_now_touches_them() {
        let db = index();
        let touches = |path: &str, present| {
            let may_declare = |path: &[u8]| path == b"new.yaml";
            let paths = [path.as_bytes()];
            touches_routes(Some(&db), b"p", &may_declare, &paths, present)
        };
        assert!(touches("a.yaml", 1) && touches("a.yaml", 0));
        assert!(touches("new.yaml", 1) && !touches("new.yaml", 0));
        assert!(!touches("c.py", 1) && !touches("d.yaml", 1));
        assert!(touches_routes(None, b"p", &|_| false, &[b"c.py"], 1));
    }

    #[test]
    fn a_route_differs_by_name_file_and_kind_of_key() {
        let db = index();
        let differ = |routes: &[(&str, &str, bool)]| {
            let fresh: Vec<_> = routes
                .iter()
                .map(|(name, file, has_key)| FreshRoute {
                    name: name.as_bytes(),
                    file: Some(file.as_bytes()),
                    has_key: *has_key,
                })
                .collect();
            routes_differ(&db, b"p", &fresh).unwrap()
        };
        let hook = ("__route__infra__/in", "b.yaml", true);
        let bound = ("__route__infra__/bound", "a.yaml", false);
        assert!(!differ(&[hook, bound]));
        // The file of a subscription may not be among those read.
        assert!(!differ(&[hook]));
        assert!(differ(&[bound]));
        assert!(differ(&[hook, ("__route__infra__/new", "a.yaml", true)]));
        assert!(differ(&[(hook.0, "a.yaml", true)]));
        assert!(differ(&[(hook.0, hook.1, false)]));
    }
}
