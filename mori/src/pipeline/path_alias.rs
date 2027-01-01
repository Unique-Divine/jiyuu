//! Path aliases of TypeScript and JavaScript, from `tsconfig.json` and
//! `jsconfig.json`, such as `@/*` for `src/*`.

/// `@/*` for `src/*`. A pattern without `*` has only the first part.
struct Alias<'a> {
    from: (&'a [u8], &'a [u8]),
    to: (&'a [u8], &'a [u8]),
    has_wildcard: bool,
}

/// Joins a path to the folder of its configuration, and follows `.` and `..`.
/// A `/` at the end stays, because the text for `*` comes after it.
fn join_target(folder: &[u8], target: &[u8]) -> Vec<u8> {
    let mut path = folder.to_vec();
    for part in target.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                let end = path.iter().rposition(|&b| b == b'/').unwrap_or(0);
                path.truncate(end);
            }
            _ => {
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend(part);
            }
        }
    }
    if target.ends_with(b"/") {
        path.push(b'/');
    }
    path
}

/// Modules have names without the extension.
fn without_extension(path: &[u8]) -> &[u8] {
    [&b".ts"[..], b".js", b".tsx", b".jsx"]
        .iter()
        .find(|end| path.len() > end.len() && path.ends_with(end))
        .map_or(path, |end| &path[..path.len() - end.len()])
}

/// The path in the project for an import, perhaps with an extension, or `None`
/// if neither an alias nor the base folder applies. The first alias that fits
/// counts.
fn resolve<'a>(
    aliases: impl IntoIterator<Item = Alias<'a>>,
    base: Option<&[u8]>,
    module: &[u8],
) -> Option<Vec<u8>> {
    let aliased = aliases.into_iter().find_map(|alias| {
        if !alias.has_wildcard {
            return (module == alias.from.0).then(|| alias.to.0.to_vec());
        }
        let rest = module.strip_prefix(alias.from.0)?;
        let rest = rest.strip_suffix(alias.from.1)?;
        Some([alias.to.0, rest, alias.to.1].concat())
    });
    // A name such as `react` is a package, and `@scope/name` as well.
    let is_path = !module.starts_with(b".")
        && !module.starts_with(b"@")
        && module.contains(&b'/');
    aliased.or_else(|| Some([base.filter(|_| is_path)?, b"/", module].concat()))
}

#[cfg(feature = "native-engine-abi")]
pub(crate) mod ffi {
    use super::{Alias, join_target, resolve, without_extension};
    use crate::delta_rows_ffi::{bytes, list};
    use crate::pkgmap::json::Document;
    use crate::settings::ffi::path;
    use crate::settings_walk::ffi::{Folder, kind};
    use crate::settings_walk::{Kind, is_within};
    use crate::sha256::Sha256;
    use std::cell::OnceCell;
    use std::cmp::Reverse;
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::fs::File;
    use std::io::Read;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::slice::from_raw_parts;

    const MAX_ALIASES: usize = 256;
    const MAX_CONFIGS: usize = 256;
    const MAX_CONFIG_BYTES: u64 = 64 * 1024;
    const MAX_DEPTH: usize = 32;
    const CAPPED: (&CStr, &[u8]) = (c"kept", b"256_of_more");
    /// Longer paths are cut, as in C.
    const FULL_LENGTH: usize = 511;
    const PATH_LENGTH: usize = 255;
    /// `CBM_PATH_ALIAS_RESULT_MAX`.
    const RESULT_CAPACITY: usize = 4096;
    /// `CBM_MEM_CLASS_OTHER`.
    const OTHER: c_int = 0;

    /// `cbm_path_alias_t`.
    #[repr(C)]
    pub(crate) struct NativeAlias {
        pub(crate) alias_prefix: *const c_char,
        alias_suffix: *const c_char,
        pub(crate) target_prefix: *const c_char,
        target_suffix: *const c_char,
        pub(crate) has_wildcard: bool,
    }

    /// `cbm_path_alias_map_t`.
    #[repr(C)]
    pub(crate) struct Map {
        pub(crate) entries: *const NativeAlias,
        pub(crate) count: c_int,
        base_url: *const c_char,
        base_is_root: bool,
    }

    /// `cbm_path_alias_scope_t`.
    #[repr(C)]
    pub(crate) struct Scope {
        dir_prefix: *const c_char,
        pub(crate) source_rel_path: *const c_char,
        pub(crate) map: *const Map,
    }

    /// `cbm_path_alias_collection_t`.
    #[repr(C)]
    pub(crate) struct Aliases {
        pub(crate) scopes: *const Scope,
        pub(crate) count: c_int,
        /// The digest of all files that a configuration extends, or null.
        pub(crate) extended: *const c_char,
    }

    unsafe extern "C" {
        fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
        fn cbm_free(class: c_int, memory: *mut c_void);
        fn cbm_log(level: c_int, message: *const c_char, ...);
        fn strdup(text: *const c_char) -> *mut c_char;
    }

    /// # Safety
    /// `rows` points to `count` rows that live as long as the result.
    pub(crate) unsafe fn rows<'a, T>(rows: *const T, count: c_int) -> &'a [T] {
        if rows.is_null() || count <= 0 {
            return &[];
        }
        // SAFETY: the caller upholds it.
        unsafe { from_raw_parts(rows, count as usize) }
    }

    /// Moves the rows to memory that `release` frees. None give null.
    fn give<T>(rows: Vec<T>) -> *const T {
        if rows.is_empty() {
            return null();
        }
        let layout = std::alloc::Layout::for_value(&rows[..]);
        // SAFETY: the block has room for the rows, which C aligns for any type,
        // and the rows move into it.
        unsafe {
            let block = cbm_alloc(OTHER, layout.size()).cast::<T>();
            if block.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            for (index, row) in rows.into_iter().enumerate() {
                block.add(index).write(row);
            }
            block
        }
    }

    fn give_text(text: &[u8]) -> *const c_char {
        give([text, b"\0"].concat()).cast()
    }

    fn release<T>(block: *const T) {
        // SAFETY: the block is null or from `give`, and nobody uses it again.
        unsafe { cbm_free(OTHER, block.cast_mut().cast()) };
    }

    fn cut(mut text: Vec<u8>, length: usize) -> Vec<u8> {
        text.truncate(length);
        text
    }

    fn open(full: &[u8]) -> Option<File> {
        File::open(path(&CString::new(full).ok()?)?).ok()
    }

    fn real(full: &[u8]) -> Option<PathBuf> {
        path(&CString::new(full).ok()?)?.canonicalize().ok()
    }

    /// The file with the text of a configuration. That is another one if the
    /// configuration is a link. `None` if the link leads out of the project or to
    /// nothing.
    pub(crate) fn text_file(root: &[u8], full: Vec<u8>) -> Option<Vec<u8>> {
        if kind(&full) != Some(Kind::Other) {
            return Some(full);
        }
        let file = real(&full)?;
        if !file.starts_with(real(root)?) {
            warn(
                c"path_alias.link_leaves_project",
                &[(c"config", &full), (c"kept", b"false")],
            );
            return None;
        }
        Some(file.into_os_string().into_encoded_bytes())
    }

    struct Config {
        /// Where the text is.
        text: Vec<u8>,
        full: Vec<u8>,
        folder: Vec<u8>,
    }

    /// Each folder has one configuration, and `tsconfig.json` comes first.
    fn find(
        root: &[u8],
        full: &[u8],
        folder: &[u8],
        depth: usize,
        excluded: &[&[u8]],
        found: &mut Vec<Config>,
        packages: &mut Vec<Vec<u8>>,
    ) {
        if found.len() >= MAX_CONFIGS || depth > MAX_DEPTH {
            return;
        }
        let Some(mut entries) = Folder::open(full) else {
            return;
        };
        let config = [&b"/tsconfig.json"[..], b"/jsconfig.json"]
            .map(|name| cut([full, name].concat(), FULL_LENGTH))
            .into_iter()
            .filter(|full| open(full).is_some())
            .find_map(|full| Some((text_file(root, full.clone())?, full)));
        if let Some((text, full)) = config {
            let folder = folder.to_vec();
            found.push(Config { text, full, folder });
        }
        while found.len() < MAX_CONFIGS
            && let Some(entry) = entries.read()
        {
            let name = entry.name();
            if name == b"package.json" {
                packages.push(folder.to_vec());
            }
            let skipped: [&[u8]; 5] =
                [b"node_modules", b"dist", b"build", b"coverage", b"target"];
            if !entry.is_folder
                || name.starts_with(b".")
                || skipped.contains(&name)
            {
                continue;
            }
            let full = cut([full, b"/", name].concat(), FULL_LENGTH);
            let folder = if folder.is_empty() {
                name.to_vec()
            } else {
                [folder, b"/", name].concat()
            };
            let folder = cut(folder, PATH_LENGTH);
            // A link can lead out of the project.
            if !is_within(&folder, excluded) && kind(&full) == Some(Kind::Folder)
            {
                find(root, &full, &folder, depth + 1, excluded, found, packages);
            }
        }
    }

    fn warn(message: &CStr, [first, second]: &[(&CStr, &[u8]); 2]) {
        const WARN: c_int = 2;
        let text = |value: &[u8]| CString::new(value).unwrap_or_default();
        let values = [text(first.1), text(second.1)];
        // SAFETY: the texts are terminated, and null ends the list.
        unsafe {
            cbm_log(
                WARN,
                message.as_ptr(),
                first.0.as_ptr(),
                values[0].as_ptr(),
                second.0.as_ptr(),
                values[1].as_ptr(),
                null::<c_char>(),
            );
        }
    }

    /// The parts before and after the first `*`.
    fn split(pattern: &[u8]) -> (&[u8], &[u8], bool) {
        match pattern.iter().position(|&b| b == b'*') {
            Some(star) => (&pattern[..star], &pattern[star + 1..], true),
            None => (pattern, b"", false),
        }
    }

    fn read_text(full: &[u8]) -> Option<Vec<u8>> {
        let mut text = Vec::new();
        open(full)?
            .take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut text)
            .ok()?;
        let fits = !text.is_empty() && text.len() as u64 <= MAX_CONFIG_BYTES;
        fits.then_some(text)
    }

    /// The path in the project of a file, after all links. `None` if it is
    /// missing or outside of the project.
    fn inside(root: &[u8], path: &[u8]) -> Option<Vec<u8>> {
        let file = real(&[root, b"/", path].concat())?;
        let parts = file.strip_prefix(real(root)?).ok()?.components();
        let parts: Vec<_> = parts
            .map(|part| part.as_os_str().as_encoded_bytes())
            .collect();
        file.is_file().then(|| parts.join(&b'/'))
    }

    /// The packages of the project.
    struct Packages<'a> {
        root: &'a [u8],
        /// The folders with a `package.json`.
        folders: Vec<Vec<u8>>,
        /// The folder of each name, or `None` if several packages have it. Few
        /// projects need them, so they are read on the first use.
        names: OnceCell<HashMap<Vec<u8>, Option<Vec<u8>>>>,
    }

    impl Packages<'_> {
        fn read(&self) -> HashMap<Vec<u8>, Option<Vec<u8>>> {
            let mut names = HashMap::new();
            for folder in &self.folders {
                let name =
                    inside(self.root, &join_target(folder, b"package.json"))
                        .and_then(|file| {
                            read_text(&[self.root, b"/", &file].concat())
                        })
                        .and_then(|text| Document::read_config(&text))
                        .and_then(|package| {
                            Some(package.root().get(c"name").string()?.to_vec())
                        });
                if let Some(name) = name {
                    names
                        .entry(name)
                        .and_modify(|first| *first = None)
                        .or_insert_with(|| Some(folder.clone()));
                }
            }
            names
        }

        /// The path that `@acme/kit/base.json` or `kit` names, if the package is
        /// one of the project.
        fn file(&self, path: &[u8]) -> Option<Vec<u8>> {
            let slashes = usize::from(path.starts_with(b"@"));
            let end = path
                .iter()
                .enumerate()
                .filter(|&(_, &b)| b == b'/')
                .nth(slashes)
                .map_or(path.len(), |(at, _)| at);
            let names = self.names.get_or_init(|| self.read());
            let folder = names.get(&path[..end])?.as_ref()?;
            let rest = path.get(end + 1..).filter(|rest| !rest.is_empty());
            Some(join_target(folder, rest.unwrap_or(b"tsconfig.json")))
        }
    }

    /// The path in the project of the file that `extends` names, or `None` for
    /// an outside package, a missing file, or one outside of the project.
    fn extended(
        packages: &Packages,
        folder: &[u8],
        name: &[u8],
    ) -> Option<Vec<u8>> {
        let path = if name.starts_with(b"./") || name.starts_with(b"../") {
            [folder, b"/", name].concat()
        } else {
            packages.file(name)?
        };
        [&b""[..], b".json"]
            .iter()
            .find_map(|end| inside(packages.root, &[&path, *end].concat()))
    }

    /// A configuration, or one that it extends.
    struct Part {
        full: Vec<u8>,
        folder: Vec<u8>,
        text: Vec<u8>,
        document: Document,
    }

    /// The configuration and all that it extends. The first one with an option
    /// counts, so the last file of a list comes before the others. Also returns
    /// whether these are all settings of its folder. They are not if it extends
    /// a file that is not read, or refers to other configurations.
    fn read(packages: &Packages, config: &Config) -> (Vec<Part>, bool) {
        let root = packages.root;
        let mut parts: Vec<Part> = Vec::new();
        let mut is_whole = true;
        let mut rest = vec![(config.text.clone(), config.folder.clone())];
        while parts.len() < MAX_DEPTH
            && let Some((full, folder)) = rest.pop()
        {
            if parts.iter().any(|part| part.full == full) {
                continue;
            }
            let document = read_text(&full)
                .and_then(|text| Some((Document::read_config(&text)?, text)));
            let Some((document, text)) = document else {
                is_whole = false;
                continue;
            };
            is_whole &= !parts.is_empty()
                || document.root().get(c"references").is_missing();
            let extends = document.root().get(c"extends");
            let names = extends.array().into_iter().flatten().chain([extends]);
            for name in names.filter_map(|name| name.string()) {
                let Some(file) = extended(packages, &folder, name) else {
                    is_whole = false;
                    continue;
                };
                let end = file.iter().rposition(|&b| b == b'/').unwrap_or(0);
                rest.push(([root, b"/", &file].concat(), file[..end].to_vec()));
            }
            parts.push(Part {
                full,
                folder,
                text,
                document,
            });
        }
        (parts, is_whole && rest.is_empty())
    }

    /// Without aliases and a base folder, the map is empty: then those of a
    /// folder above do not count. `None` if that is not certain. All targets
    /// after the first one do not count.
    fn map(config: &Config, parts: &[Part], is_whole: bool) -> Option<Map> {
        let option = |key| {
            parts.iter().find_map(|part| {
                let options = part.document.root().get(c"compilerOptions");
                let value = options.get(key);
                (!value.is_missing()).then_some((part, value))
            })
        };
        let base = option(c"baseUrl")
            .and_then(|(part, base)| Some((&part.folder[..], base.string()?)));
        let paths = option(c"paths");
        if paths.is_none() && base.is_none() && !is_whole {
            return None;
        }
        // `${configDir}` is the folder of the configuration itself.
        let join = |folder: &[u8], target: &[u8]| match target
            .strip_prefix(b"${configDir}")
        {
            Some(rest) => join_target(&config.folder, rest),
            None => join_target(folder, target),
        };
        let base = base
            .filter(|(_, base)| !base.is_empty())
            .map(|(folder, base)| join(folder, base));
        let base_is_root = base.as_ref().is_some_and(Vec::is_empty);
        let base = base.filter(|base| !base.is_empty());
        // Like in TypeScript, `paths` count from the `baseUrl`, or without one
        // from the folder of their file.
        let folder = match (paths, &base) {
            (_, Some(base)) => base,
            (Some((part, _)), None) if !base_is_root => &part.folder,
            _ => &b""[..],
        };
        let pairs = || paths.into_iter().flat_map(|(_, paths)| paths.pairs());
        let mut aliases: Vec<_> = pairs()
            .filter_map(|(pattern, targets)| {
                let target = targets.array()?.next()?.string()?;
                Some((split(pattern.string()?), split(target)))
            })
            .take(MAX_ALIASES)
            .collect();
        if pairs().count() > MAX_ALIASES {
            warn(
                c"path_alias.entries.cap_hit",
                &[(c"config", &config.full), CAPPED],
            );
        }
        aliases.sort_by_key(|((prefix, ..), _)| Reverse(prefix.len()));
        let entries: Vec<_> = aliases
            .into_iter()
            .map(|(from, to)| NativeAlias {
                alias_prefix: give_text(from.0),
                alias_suffix: give_text(from.1),
                target_prefix: give_text(&join(folder, to.0)),
                target_suffix: give_text(to.1),
                has_wildcard: from.2,
            })
            .collect();
        Some(Map {
            count: entries.len() as c_int,
            entries: give(entries),
            base_url: base.map_or(null(), |base| give_text(&base)),
            base_is_root,
        })
    }

    /// Null if the project has no aliases. The nearest folder comes first.
    #[unsafe(no_mangle)]
    pub(crate) unsafe extern "C" fn cbm_load_path_aliases_excluded(
        root: *const c_char,
        excluded: *const *const c_char,
        excluded_count: c_int,
    ) -> *const Aliases {
        if root.is_null() {
            return null();
        }
        // SAFETY: C lends the texts for the call.
        let (root, excluded) = unsafe {
            (bytes(root), list(excluded, excluded_count.max(0) as usize))
        };
        let mut configs = Vec::new();
        let mut folders = Vec::new();
        find(root, root, b"", 0, &excluded, &mut configs, &mut folders);
        let packages = Packages {
            root,
            folders,
            names: OnceCell::new(),
        };
        if configs.len() >= MAX_CONFIGS {
            warn(c"path_alias.files.cap_hit", &[(c"repo", root), CAPPED]);
        }
        let mut extended = BTreeMap::new();
        let mut maps: Vec<_> = configs
            .into_iter()
            .filter_map(|config| {
                let (parts, is_whole) = read(&packages, &config);
                let map = map(&config, &parts, is_whole);
                let others = parts.into_iter().skip(1);
                extended.extend(others.map(|part| (part.full, part.text)));
                Some((map?, config))
            })
            .collect();
        if maps.iter().all(|(map, _)| is_empty(map)) {
            return null();
        }
        maps.sort_by_key(|(_, config)| Reverse(config.folder.len()));
        let scopes: Vec<_> = maps
            .into_iter()
            .map(|(map, Config { full, folder, .. })| {
                let name = full.rsplit(|&b| b == b'/').next().unwrap_or(&full);
                let source = if folder.is_empty() {
                    name.to_vec()
                } else {
                    [&folder, &b"/"[..], name].concat()
                };
                Scope {
                    dir_prefix: give_text(&folder),
                    source_rel_path: give_text(&source),
                    map: give(vec![map]),
                }
            })
            .collect();
        let mut digest = Sha256::new();
        for (full, text) in &extended {
            digest.update(&full[root.len()..]);
            digest.update(&(text.len() as u64).to_le_bytes());
            digest.update(text);
        }
        give(vec![Aliases {
            count: scopes.len() as c_int,
            scopes: give(scopes),
            extended: if extended.is_empty() {
                null()
            } else {
                give_text(digest.hex().as_bytes())
            },
        }])
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_load_path_aliases(
        root: *const c_char,
    ) -> *const Aliases {
        // SAFETY: C lends the root for the call.
        unsafe { cbm_load_path_aliases_excluded(root, null(), 0) }
    }

    #[unsafe(no_mangle)]
    pub(crate) unsafe extern "C" fn cbm_path_alias_collection_free(
        all: *const Aliases,
    ) {
        // SAFETY: the list is null or from the loader, and C gives it back.
        unsafe {
            let Some(list) = all.as_ref() else { return };
            for scope in rows(list.scopes, list.count) {
                if let Some(map) = scope.map.as_ref() {
                    for alias in rows(map.entries, map.count) {
                        release(alias.alias_prefix);
                        release(alias.alias_suffix);
                        release(alias.target_prefix);
                        release(alias.target_suffix);
                    }
                    release(map.entries);
                    release(map.base_url);
                }
                release(scope.map);
                release(scope.dir_prefix);
                release(scope.source_rel_path);
            }
            release(list.scopes);
            release(list.extended);
        }
        release(all);
    }

    fn is_empty(map: &Map) -> bool {
        map.count == 0 && map.base_url.is_null() && !map.base_is_root
    }

    /// The aliases of the nearest folder above the file that `wanted` is true
    /// for, or null.
    ///
    /// # Safety
    /// Both are null or alive.
    unsafe fn find_scope(
        all: *const Aliases,
        file: *const c_char,
        wanted: impl Fn(&Map) -> bool,
    ) -> *const Map {
        if file.is_null() {
            return null();
        }
        // SAFETY: the caller upholds it.
        unsafe {
            let Some(all) = all.as_ref() else {
                return null();
            };
            let file = bytes(file);
            rows(all.scopes, all.count)
                .iter()
                .find(|scope| {
                    let folder = bytes(scope.dir_prefix);
                    let is_above = folder.is_empty()
                        || file.strip_prefix(folder).is_some_and(|rest| {
                            rest.is_empty() || rest.starts_with(b"/")
                        });
                    is_above && scope.map.as_ref().is_some_and(&wanted)
                })
                .map_or(null(), |scope| scope.map)
        }
    }

    /// The aliases of the nearest folder above the file, or null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_path_alias_find_for_file(
        all: *const Aliases,
        file: *const c_char,
    ) -> *const Map {
        // SAFETY: C lends the list and the path for the call.
        unsafe { find_scope(all, file, |_| true) }
    }

    /// As [`cbm_path_alias_find_for_file`], past each configuration that has no
    /// aliases and no base folder.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_path_alias_find_past_empty(
        all: *const Aliases,
        file: *const c_char,
    ) -> *const Map {
        // SAFETY: as above.
        unsafe { find_scope(all, file, |map| !is_empty(map)) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_path_alias_base_url(
        map: *const Map,
    ) -> *const c_char {
        // SAFETY: the map is null or alive.
        unsafe { map.as_ref() }.map_or(null(), |map| map.base_url)
    }

    /// The folder of `baseUrl`, which is empty for the project folder. Null
    /// without a `baseUrl`.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_path_alias_base_folder(
        map: *const Map,
    ) -> *const c_char {
        // SAFETY: the map is null or alive.
        match unsafe { map.as_ref() } {
            Some(map) if map.base_is_root => c"".as_ptr(),
            map => map.map_or(null(), |map| map.base_url),
        }
    }

    /// `None` also if the path has no room, with its extension and its end, in
    /// `capacity` bytes.
    ///
    /// # Safety
    /// Both are null or alive.
    unsafe fn resolve_native(
        map: *const Map,
        module: *const c_char,
        capacity: usize,
    ) -> Option<Vec<u8>> {
        if module.is_null() {
            return None;
        }
        // SAFETY: the caller upholds it.
        unsafe {
            let map = map.as_ref()?;
            let aliases =
                rows(map.entries, map.count).iter().map(|alias| Alias {
                    from: (bytes(alias.alias_prefix), bytes(alias.alias_suffix)),
                    to: (bytes(alias.target_prefix), bytes(alias.target_suffix)),
                    has_wildcard: alias.has_wildcard,
                });
            let base = (!map.base_url.is_null()).then(|| bytes(map.base_url));
            resolve(aliases, base, bytes(module))
                .filter(|path| path.len() < capacity)
                .map(|path| without_extension(&path).to_vec())
        }
    }

    /// Writes the path with its end to `out`, or returns false if there is none
    /// or it does not fit.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_path_alias_resolve_into(
        map: *const Map,
        module: *const c_char,
        out: *mut c_char,
        capacity: usize,
    ) -> bool {
        if out.is_null() {
            return false;
        }
        // SAFETY: C lends the map, the text, and `capacity` bytes.
        unsafe {
            let Some(path) = resolve_native(map, module, capacity) else {
                return false;
            };
            out.copy_from_nonoverlapping(path.as_ptr().cast(), path.len());
            *out.add(path.len()) = 0;
            crate::ffi_output::written(out, path.len() + 1);
        }
        true
    }

    /// The path, which C frees with `free`, or null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_path_alias_resolve(
        map: *const Map,
        module: *const c_char,
    ) -> *mut c_char {
        // SAFETY: C lends the map and the text. The copy is terminated.
        unsafe { resolve_native(map, module, RESULT_CAPACITY) }
            .and_then(|path| CString::new(path).ok())
            .map_or(null_mut(), |path| unsafe { strdup(path.as_ptr()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_relative_to_the_folder_of_the_configuration() {
        for (folder, target, expected) in [
            ("", "src/", "src/"),
            ("apps/web", "./src//x", "apps/web/src/x"),
            ("apps/web", "../../packages/", "packages/"),
            ("apps", "../../x", "x"),
            ("apps", "", "apps"),
            ("", "./", "/"),
        ] {
            let found = join_target(folder.as_bytes(), target.as_bytes());
            assert_eq!(found, expected.as_bytes(), "{folder} {target}");
        }
    }

    #[test]
    fn an_alias_comes_before_the_base_folder() {
        let find = |base: Option<&str>, module: &str| {
            let alias = |from: (&'static str, &'static str),
                         to: &'static str| Alias {
                from: (from.0.as_bytes(), from.1.as_bytes()),
                to: (to.as_bytes(), b""),
                has_wildcard: from.0 != "config",
            };
            let aliases = [
                alias(("config", ""), "src/config.ts"),
                alias(("@/", "/ui"), "ui/"),
                alias(("@/", ""), "src/"),
            ];
            resolve(aliases, base.map(str::as_bytes), module.as_bytes()).map(
                |path| {
                    String::from_utf8(without_extension(&path).to_vec()).unwrap()
                },
            )
        };
        assert_eq!(find(None, "config").unwrap(), "src/config");
        assert_eq!(find(None, "@/a/ui").unwrap(), "ui/a");
        assert_eq!(find(None, "@/a.tsx").unwrap(), "src/a");
        assert_eq!(find(Some("lib"), "a/b").unwrap(), "lib/a/b");
        for (base, module) in [
            (None, "a/b"),
            (Some("lib"), "react"),
            (Some("lib"), "./a"),
            (Some("lib"), "@scope/a"),
            (Some("lib"), ""),
        ] {
            assert_eq!(find(base, module), None, "{module}");
        }
    }
}
