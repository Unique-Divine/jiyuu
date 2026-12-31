//! Which URLs in configuration files are routes that the service itself serves,
//! such as the endpoint of a push subscription. All other URLs there refer to
//! something else, and some files hold secrets.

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

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use crate::delta_rows_ffi::bytes;
    use crate::settings::ffi::path;
    use std::ffi::{CString, c_char};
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
}
