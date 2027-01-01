//! Collect the rows for all that an index depends on.

use super::files::{FileInfo, Input, add_file, add_files};
use super::{
    ERROR, FileHash, Manifest, build, cbm_pipeline_frozen_checkpoint,
    mori_manifest_add_digest,
};
use crate::delta_rows_ffi::{bytes, list};
use crate::path_alias::ffi::{
    Aliases, cbm_load_path_aliases_excluded, cbm_path_alias_collection_free,
    rows as scopes, text_file,
};
use crate::settings_walk::{ffi::walk_settings, join};
use crate::sha256::Sha256;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Display;
use std::ptr;
use std::time::Instant;

/// `cbm_manifest_inputs_t`.
#[repr(C)]
struct Inputs {
    project: *const c_char,
    root: *const c_char,
    files: *const FileInfo,
    file_count: c_int,
    workers: c_int,
    excluded: *const *const c_char,
    excluded_count: c_int,
    git_digest: *const c_char,
    /// Null if the configuration is not available.
    global_config: *const c_char,
    project_config: *const c_char,
    /// Null in an ordinary run.
    frozen: *mut c_void,
    /// Null, or room for `STOPPED_BY_SIZE` bytes.
    stopped_by: *mut c_char,
}

/// `CBM_PIPELINE_STOPPED_BY_SIZE`.
const STOPPED_BY_SIZE: usize = 4096;

unsafe extern "C" {
    fn cbm_pipeline_frozen_manifest_dispatch(pipeline: *mut c_void);
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

fn result(status: c_int) -> Result<(), c_int> {
    if status == 0 { Ok(()) } else { Err(status) }
}

/// The Git state and the two configurations, which are not files. `extended` is
/// the digest of the files that a `tsconfig.json` extends. It is a part of the
/// second configuration, so that the others keep their digest without it.
unsafe fn add_settings(
    rows: &mut Manifest,
    inputs: &Inputs,
    extended: Option<&[u8]>,
) -> Result<(), c_int> {
    let mut absent = Sha256::new();
    absent.update(b"cbm-userconfig-unavailable-v1");
    let absent = CString::new(absent.hex()).map_err(|_| ERROR)?;
    let with_extended;
    let project_config = match extended {
        None => inputs.project_config,
        Some(extended) => {
            let mut digest = Sha256::new();
            if !inputs.project_config.is_null() {
                // SAFETY: the text is terminated.
                digest.update(unsafe { bytes(inputs.project_config) });
            }
            digest.update(extended);
            with_extended = CString::new(digest.hex()).map_err(|_| ERROR)?;
            with_extended.as_ptr()
        }
    };
    let settings = [
        (
            c".codebase-memory/.semantic-input/git-context-v1",
            inputs.git_digest,
        ),
        (
            c".codebase-memory/.semantic-input/global-extension-config-v1",
            inputs.global_config,
        ),
        (
            c".codebase-memory/.semantic-input/project-extension-config-v1",
            project_config,
        ),
    ];
    for (path, digest) in settings {
        let digest = if digest.is_null() {
            absent.as_ptr()
        } else {
            digest
        };
        // SAFETY: the texts are terminated, and the function copies them.
        result(unsafe {
            mori_manifest_add_digest(
                ptr::from_mut(rows).cast(),
                inputs.project,
                path.as_ptr(),
                digest,
                0,
                0,
            )
        })?;
    }
    Ok(())
}

fn log_time(started: Instant, files: c_int, workers: c_int) {
    const INFO: c_int = 1;
    let text = |value: &dyn Display| {
        CString::new(value.to_string()).unwrap_or_default()
    };
    let time = text(&started.elapsed().as_millis());
    let (files, workers) = (text(&files), text(&workers));
    // SAFETY: the texts are terminated, and null ends the list.
    unsafe {
        cbm_log(
            INFO,
            c"pass.timing".as_ptr(),
            c"pass".as_ptr(),
            c"semantic_manifest_hash".as_ptr(),
            c"files".as_ptr(),
            files.as_ptr(),
            c"workers".as_ptr(),
            workers.as_ptr(),
            c"elapsed_ms".as_ptr(),
            time.as_ptr(),
            ptr::null::<c_char>(),
        );
    }
}

/// The files that define path aliases.
unsafe fn add_alias_files(
    rows: &mut Manifest,
    inputs: &Inputs,
    aliases: Option<&Aliases>,
) -> Result<(), c_int> {
    // SAFETY: C lends the inputs, and the caller keeps the list.
    unsafe {
        result(cbm_pipeline_frozen_checkpoint(inputs.frozen))?;
        aliases
            .map_or(&[][..], |all| scopes(all.scopes, all.count))
            .iter()
            .filter(|file| !file.source_rel_path.is_null())
            .try_for_each(|file| {
                let path = file.source_rel_path;
                // The row has the path of a link and the digest of the text
                // behind it.
                let root = bytes(inputs.root);
                let full =
                    text_file(root, join(root, bytes(path))?).ok_or(ERROR)?;
                let full = CString::new(full).map_err(|_| ERROR)?;
                result(add_file(
                    rows,
                    inputs.project,
                    &Input::new(path, full.as_ptr()),
                    inputs.frozen,
                ))
            })
    }
}

unsafe fn collect(
    rows: &mut Manifest,
    inputs: &Inputs,
    aliases: Option<&Aliases>,
) -> Result<(), c_int> {
    // SAFETY: C lends the inputs for the build.
    unsafe {
        result(cbm_pipeline_frozen_checkpoint(inputs.frozen))?;
        let extended = aliases
            .map(|all| all.extended)
            .filter(|digest| !digest.is_null())
            .map(|digest| bytes(digest));
        add_settings(rows, inputs, extended)?;
        let is_ordinary = inputs.frozen.is_null();
        if !is_ordinary && inputs.file_count > 0 {
            cbm_pipeline_frozen_manifest_dispatch(inputs.frozen);
        }
        let started = Instant::now();
        let added = add_files(
            rows,
            inputs.project,
            inputs.files,
            inputs.file_count,
            if is_ordinary {
                inputs.workers.max(1) as usize
            } else {
                1
            },
            inputs.frozen,
        );
        if is_ordinary {
            log_time(started, inputs.file_count, inputs.workers);
        }
        result(added)?;
        walk_settings(
            bytes(inputs.root),
            list(inputs.excluded, inputs.excluded_count.max(0) as usize),
            inputs.frozen,
            &mut |path: &CStr, full: &CStr| {
                let file = Input::new(path.as_ptr(), full.as_ptr());
                add_file(rows, inputs.project, &file, inputs.frozen)
            },
        )?;
        add_alias_files(rows, inputs, aliases)
    }
}

/// Returns 0 and sets both outputs, or the error that stopped the build.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_build_manifest(
    inputs: &Inputs,
    out: *mut *mut FileHash,
    count: *mut c_int,
) -> c_int {
    // SAFETY: C lends the inputs and the outputs for the build.
    unsafe {
        build(
            |rows| {
                let aliases = cbm_load_path_aliases_excluded(
                    inputs.root,
                    inputs.excluded,
                    inputs.excluded_count,
                );
                let status =
                    collect(rows, inputs, aliases.as_ref()).err().unwrap_or(0);
                cbm_path_alias_collection_free(aliases);
                // An earlier build of this run may have left a name.
                let path = rows
                    .stopped_by
                    .as_deref()
                    .filter(|path| path.count_bytes() < STOPPED_BY_SIZE)
                    .unwrap_or_default();
                if !inputs.stopped_by.is_null() {
                    inputs.stopped_by.copy_from_nonoverlapping(
                        path.as_ptr(),
                        path.count_bytes() + 1,
                    );
                }
                status
            },
            inputs.frozen,
            out,
            count,
        )
    }
}
