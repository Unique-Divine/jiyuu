//! Plan an incremental closure repair against the previous generation.

use crate::closed_files::TAKEN_OVER;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::slice;

/// Layout of `cbm_file_hash_t` in `store.h`.
#[repr(C)]
struct FileHash {
    project: *const c_char,
    path: *const c_char,
    sha256: *const c_char,
    mtime_ns: i64,
    size: i64,
}

/// Layout of `closure_manifest_delta_t` in `pipeline_incremental.c`.
#[repr(C)]
struct ManifestDelta {
    stored: *const FileHash,
    fresh: *const FileHash,
    semantic_input_prefix: *const c_char,
    git_context_path: *const c_char,
    paths: *mut *mut c_char,
    stored_count: c_int,
    fresh_count: c_int,
    changed_count: c_int,
    deleted_count: c_int,
    /// Only the commit or the branch moved.
    git_only: bool,
}

type PathFn = unsafe extern "C" fn(*mut c_void, *const c_char) -> bool;

/// C validates both manifest arrays and their path and digest strings before
/// calling the planner. The output buffer holds one slot per input row.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_classify_manifest(
    delta: *mut ManifestDelta,
    context: *mut c_void,
    discovered: PathFn,
    try_seed_alias: PathFn,
    closed: PathFn,
) -> *const c_char {
    // SAFETY: the caller lends an exclusive request for this call.
    let delta = unsafe { &mut *delta };
    let Some(capacity) = delta.stored_count.checked_add(delta.fresh_count)
    else {
        return c"alloc".as_ptr();
    };
    if capacity == 0 {
        return c"no_file_delta".as_ptr();
    }
    // SAFETY: each nonempty manifest array stays live and initialized, and
    // the output buffer is disjoint from them and sized by the caller.
    let (stored, fresh, paths, semantic_input_prefix, git_context) = unsafe {
        (
            manifest_rows(delta.stored, delta.stored_count),
            manifest_rows(delta.fresh, delta.fresh_count),
            slice::from_raw_parts_mut(delta.paths, capacity as usize),
            CStr::from_ptr(delta.semantic_input_prefix).to_bytes(),
            CStr::from_ptr(delta.git_context_path).to_bytes(),
        )
    };

    let mut old_digests = HashMap::new();
    let mut fresh_paths = HashSet::new();
    if old_digests.try_reserve(stored.len()).is_err()
        || fresh_paths.try_reserve(fresh.len()).is_err()
    {
        return c"alloc".as_ptr();
    }
    for row in stored {
        // SAFETY: both strings belong to a validated, live manifest row.
        let (path, digest) = unsafe {
            (
                CStr::from_ptr(row.path).to_bytes(),
                CStr::from_ptr(row.sha256).to_bytes(),
            )
        };
        old_digests.insert(path, digest);
    }

    let mut changed = 0;
    let mut governed_seeded = false;
    let mut git_moved = false;
    for row in fresh {
        // SAFETY: both strings belong to a validated, live manifest row.
        let path = unsafe { CStr::from_ptr(row.path).to_bytes() };
        let digest = unsafe { CStr::from_ptr(row.sha256).to_bytes() };
        fresh_paths.insert(path);
        let old_digest = old_digests.get(path).copied();
        if old_digest == Some(digest) {
            continue;
        }
        if old_digest == Some(TAKEN_OVER.as_bytes()) {
            return c"closed_file_opened".as_ptr();
        }
        // A commit or a branch switch changes no file by itself. The repair
        // refreshes the Branch node and the file history from Git.
        if path == git_context {
            git_moved = true;
            continue;
        }
        if path.starts_with(semantic_input_prefix) {
            return c"semantic_input_changed".as_ptr();
        }
        // SAFETY: the matching callbacks borrow this context and path only
        // during their calls. Alias seeding updates C-owned scratch state.
        if unsafe { discovered(context, row.path) } {
            paths[changed] = row.path.cast_mut();
            changed += 1;
        } else if unsafe { try_seed_alias(context, row.path) } {
            governed_seeded = true;
        } else {
            return c"control_file_changed".as_ptr();
        }
    }

    let mut end = changed;
    let mut closed_found = false;
    for row in stored {
        // SAFETY: this string belongs to a validated, live manifest row.
        let path = unsafe { CStr::from_ptr(row.path).to_bytes() };
        if fresh_paths.contains(path) {
            continue;
        }
        // A file that Mori may not read any more is still there. It changes no
        // other file, and its rows stay.
        // SAFETY: the context and path stay live through the callback.
        if unsafe { closed(context, row.path) } {
            closed_found = true;
            continue;
        }
        // Preserve the C treatment of absent rows, including virtual rows.
        // SAFETY: the context and path stay live through both callbacks.
        if unsafe {
            !discovered(context, row.path) && try_seed_alias(context, row.path)
        } {
            governed_seeded = true;
        } else {
            paths[end] = row.path.cast_mut();
            end += 1;
        }
    }

    if end == 0 && !governed_seeded && !git_moved && !closed_found {
        return c"no_file_delta".as_ptr();
    }
    delta.changed_count = changed as c_int;
    delta.deleted_count = (end - changed) as c_int;
    delta.git_only = end == 0 && !governed_seeded && !closed_found;
    std::ptr::null()
}

/// The caller owns `count` initialized rows, or may pass NULL for zero rows.
unsafe fn manifest_rows<'a>(
    rows: *const FileHash,
    count: c_int,
) -> &'a [FileHash] {
    if count == 0 {
        &[]
    } else {
        // SAFETY: the caller owns the nonempty array for this borrow.
        unsafe { slice::from_raw_parts(rows, count as usize) }
    }
}

#[repr(C)]
struct PlanRun {
    _opaque: [u8; 0],
}

type PlanCheck = unsafe extern "C" fn(*mut PlanRun) -> *const c_char;

#[repr(C)]
struct PlanOps {
    budget_floor_files: c_int,
    budget_percent: c_int,
    classify_manifest: PlanCheck,
    check_doc_scope: PlanCheck,
    check_k8s: PlanCheck,
    check_terraform: PlanCheck,
    check_graphql: PlanCheck,
    check_ansible: PlanCheck,
    check_stem_marks: PlanCheck,
    check_env_join: PlanCheck,
    probe_surfaces_and_dependents: PlanCheck,
    find_name_users: PlanCheck,
    find_edge_writers: PlanCheck,
    check_infra_dependents: PlanCheck,
    expand_members: PlanCheck,
    member_count: unsafe extern "C" fn(*const PlanRun) -> c_int,
    materialize: unsafe extern "C" fn(*mut PlanRun, c_int) -> *const c_char,
    check_graphql_plan: PlanCheck,
    finish: unsafe extern "C" fn(*mut PlanRun, *const c_char) -> c_int,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_plan(
    run: *mut PlanRun,
    ops: &PlanOps,
    file_count: c_int,
) -> c_int {
    // SAFETY: C lends the state and callback table for synchronous use. Each
    // callback returns NULL or a decline reason valid through finish.
    unsafe {
        let decline = (|| {
            for check in [
                ops.classify_manifest,
                ops.check_doc_scope,
                ops.check_k8s,
                ops.check_terraform,
                ops.check_graphql,
                ops.check_ansible,
                ops.check_stem_marks,
                ops.check_env_join,
                ops.probe_surfaces_and_dependents,
                ops.find_name_users,
                ops.find_edge_writers,
                ops.check_infra_dependents,
                ops.expand_members,
            ] {
                let reason = check(run);
                if !reason.is_null() {
                    return reason;
                }
            }

            // A deletion can require a purge even with no files to reparse.
            let members = (ops.member_count)(run);
            if members > ops.budget_floor_files
                && i64::from(members) * 100
                    > i64::from(file_count) * i64::from(ops.budget_percent)
            {
                return c"budget_exceeded".as_ptr();
            }

            let reason = (ops.materialize)(run, members);
            if !reason.is_null() {
                return reason;
            }
            (ops.check_graphql_plan)(run)
        })();

        (ops.finish)(run, decline)
    }
}

/// Whether the previous generation's SwiftPM target-path inputs are current.
///
/// The caller lends both arrays and their non-null path and digest strings for
/// the call. Negative counts, absent arrays and missing strings fail closed.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_swift_metadata_current(
    metadata_current: bool,
    stored: *const FileHash,
    stored_count: c_int,
    fresh: *const FileHash,
    fresh_count: c_int,
) -> bool {
    if !metadata_current {
        return false;
    }
    // SAFETY: the caller lends both arrays. Validation rejects missing rows
    // or strings before the path and digest comparison.
    let Some(stored) = (unsafe { checked_manifest_rows(stored, stored_count) })
    else {
        return false;
    };
    // SAFETY: the fresh rows follow the same borrowing contract as stored.
    let Some(fresh) = (unsafe { checked_manifest_rows(fresh, fresh_count) })
    else {
        return false;
    };

    let mut fresh_digests = HashMap::new();
    for row in fresh {
        // SAFETY: these are validated, live manifest strings.
        let path = unsafe { CStr::from_ptr(row.path) }.to_bytes();
        if !is_swift_manifest(path) {
            continue;
        }
        // SAFETY: the digest shares the path's lifetime.
        let digest = unsafe { CStr::from_ptr(row.sha256) }.to_bytes();
        if fresh_digests.try_reserve(1).is_err()
            || fresh_digests.insert(path, digest).is_some()
        {
            return false;
        }
    }

    let mut matched = 0;
    for row in stored {
        // SAFETY: these are validated, live manifest strings.
        let path = unsafe { CStr::from_ptr(row.path) }.to_bytes();
        if !is_swift_manifest(path) {
            continue;
        }
        // SAFETY: the digest shares the path's lifetime.
        let digest = unsafe { CStr::from_ptr(row.sha256) }.to_bytes();
        if fresh_digests.get(path).copied() != Some(digest) {
            return false;
        }
        // Count each stored row, preserving duplicate-row behavior.
        matched += 1;
    }
    matched == fresh_digests.len()
}

fn is_swift_manifest(path: &[u8]) -> bool {
    path == b"Package.swift" || path.ends_with(b"/Package.swift")
}

/// Each nonempty array belongs to the caller for the returned borrow.
unsafe fn checked_manifest_rows<'a>(
    rows: *const FileHash,
    count: c_int,
) -> Option<&'a [FileHash]> {
    if count < 0 || (count > 0 && rows.is_null()) {
        return None;
    }
    // SAFETY: the caller lends initialized rows, and the count and pointer
    // are valid for creating the slice.
    let rows = unsafe { manifest_rows(rows, count) };
    rows.iter()
        .all(|row| !row.path.is_null() && !row.sha256.is_null())
        .then_some(rows)
}

#[repr(C)]
struct SurfacePlan {
    _opaque: [u8; 0],
}

#[repr(C)]
struct SurfacePartitionRows {
    path: *const c_char,
    stored: *const c_void,
    fresh: *const c_void,
    /// The previous generation did not have this file.
    added: bool,
}

type PartitionRowCheck =
    unsafe extern "C" fn(*mut SurfacePlan, *const SurfacePartitionRows) -> bool;
type PartitionAppend = unsafe extern "C" fn(*mut SurfacePlan, *const c_char);

#[repr(C)]
struct SurfacePartitionOps {
    allocate: unsafe extern "C" fn(*mut SurfacePlan) -> bool,
    lookup: unsafe extern "C" fn(
        *mut SurfacePlan,
        c_int,
        bool,
    ) -> *const SurfacePartitionRows,
    namespace_decline: unsafe extern "C" fn(
        *mut SurfacePlan,
        *const SurfacePartitionRows,
    ) -> *const c_char,
    equal_hash: PartitionRowCheck,
    adds_names: PartitionRowCheck,
    scope_repairable: PartitionRowCheck,
    append_body: PartitionAppend,
    append_changed: PartitionAppend,
    append_deleted: PartitionAppend,
    mark_deleted_scope_changed: unsafe extern "C" fn(*mut SurfacePlan),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_partition_targets(
    state: *mut SurfacePlan,
    changed: c_int,
    deleted: c_int,
    ops: &SurfacePartitionOps,
) -> *const c_char {
    // SAFETY: Native code owns the state, target block, and removed-name
    // scratch. Each lookup returns a native-initialized tuple, live until the
    // next lookup. We read its pointers without dereferencing the rows or path
    // and pass the same native tuple to callbacks.
    unsafe {
        if !(ops.allocate)(state) {
            return c"alloc".as_ptr();
        }
        for i in 0..changed {
            let rows = (ops.lookup)(state, i, false);
            if (*rows).fresh.is_null()
                || ((*rows).stored.is_null() && !(*rows).added)
            {
                return c"missing_surface_row".as_ptr();
            }
            if (*rows).added {
                (ops.append_changed)(state, (*rows).path);
                continue;
            }
            let decline = (ops.namespace_decline)(state, rows);
            if !decline.is_null() {
                return decline;
            }
            if (ops.equal_hash)(state, rows) {
                (ops.append_body)(state, (*rows).path);
                continue;
            }
            if (ops.adds_names)(state, rows) {
                return c"added_definition_names".as_ptr();
            }
            if !(ops.scope_repairable)(state, rows) {
                return c"doc_scope_changed".as_ptr();
            }
            (ops.append_changed)(state, (*rows).path);
        }
        for i in 0..deleted {
            let rows = (ops.lookup)(state, i, true);
            let decline = (ops.namespace_decline)(state, rows);
            if !decline.is_null() {
                return decline;
            }
            (ops.append_deleted)(state, (*rows).path);
            if !(*rows).stored.is_null() && !(ops.scope_repairable)(state, rows)
            {
                (ops.mark_deleted_scope_changed)(state);
            }
        }
    }
    std::ptr::null()
}

type SurfaceCheck = unsafe extern "C" fn(*mut SurfacePlan) -> *const c_char;

#[repr(C)]
struct SurfaceOps {
    load_stored: SurfaceCheck,
    load_doc_links: SurfaceCheck,
    index_rows: SurfaceCheck,
    probe: SurfaceCheck,
    partition_targets: SurfaceCheck,
    release_row_index: unsafe extern "C" fn(*mut SurfacePlan),
    query_dependents: unsafe extern "C" fn(*mut SurfacePlan, bool) -> bool,
    release_targets: unsafe extern "C" fn(*mut SurfacePlan),
    deleted_doc_scope_changed: unsafe extern "C" fn(*const SurfacePlan) -> bool,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_probe_surfaces_and_dependents(
    state: *mut SurfacePlan,
    ops: &SurfaceOps,
) -> *const c_char {
    // SAFETY: the native caller owns state and all scratch storage. Each
    // operation uses that same state, and reasons outlive scratch cleanup.
    unsafe {
        let decline = (|| {
            for check in [
                ops.load_stored,
                ops.load_doc_links,
                ops.index_rows,
                ops.probe,
                ops.partition_targets,
            ] {
                let reason = check(state);
                if !reason.is_null() {
                    return reason;
                }
            }
            std::ptr::null()
        })();
        (ops.release_row_index)(state);

        // A failed query takes precedence over a deleted file's scope change.
        let decline = if decline.is_null()
            && (!(ops.query_dependents)(state, false)
                || !(ops.query_dependents)(state, true))
        {
            c"dependent_query_failed".as_ptr()
        } else {
            decline
        };
        (ops.release_targets)(state);

        if decline.is_null() && (ops.deleted_doc_scope_changed)(state) {
            c"doc_scope_changed".as_ptr()
        } else {
            decline
        }
    }
}

type MemberCheck = unsafe extern "C" fn(*const PlanRun, *const c_char) -> bool;
type MemberAction = unsafe extern "C" fn(*mut PlanRun);
type MemberRowAdmission =
    unsafe extern "C" fn(*mut PlanRun, *const c_char, *const MemberOps) -> bool;

#[repr(C)]
struct MemberPaths {
    changed: *const *const c_char,
    changed_count: c_int,
    dependents: *const *const c_char,
    dependent_count: c_int,
    line_docs: *const *const c_char,
    line_doc_count: c_int,
}

#[repr(C)]
struct MemberOps {
    discovered: MemberCheck,
    contains: MemberCheck,
    insert: unsafe extern "C" fn(*mut PlanRun, *const c_char),
    variants: PlanCheck,
    binds_lines: MemberCheck,
    count_line: MemberAction,
    name_rows: MemberAction,
    path_rows: MemberAction,
    walk_rows:
        unsafe extern "C" fn(*mut PlanRun, MemberRowAdmission, *const MemberOps),
}

unsafe extern "C" fn admit_member_row(
    run: *mut PlanRun,
    path: *const c_char,
    ops: *const MemberOps,
) -> bool {
    // SAFETY: The native hash walk lends one path and the operation table
    // synchronously. Insertion touches the separate closure set.
    unsafe {
        let ops = &*ops;
        if !(ops.discovered)(run, path) || (ops.contains)(run, path) {
            return false;
        }
        (ops.insert)(run, path);
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_expand_members(
    run: *mut PlanRun,
    paths: &MemberPaths,
    ops: &MemberOps,
) -> *const c_char {
    // SAFETY: C owns the three arrays and their paths through the call.
    // The callbacks preserve those arrays while querying or inserting members.
    unsafe {
        for index in 0..paths.changed_count {
            let path = *paths.changed.add(index as usize);
            if !(ops.contains)(run, path) {
                (ops.insert)(run, path);
            }
        }
        for index in 0..paths.dependent_count {
            let path = *paths.dependents.add(index as usize);
            if !(ops.discovered)(run, path) {
                return c"dependent_not_discovered".as_ptr();
            }
            if !(ops.contains)(run, path) {
                (ops.insert)(run, path);
            }
        }
        let decline = (ops.variants)(run);
        if !decline.is_null() {
            return decline;
        }
        for index in 0..paths.line_doc_count {
            let path = *paths.line_docs.add(index as usize);
            if (ops.binds_lines)(run, path) && !(ops.contains)(run, path) {
                (ops.insert)(run, path);
                (ops.count_line)(run);
            }
        }
        (ops.name_rows)(run);
        (ops.path_rows)(run);
        (ops.walk_rows)(run, admit_member_row, ops);
    }
    std::ptr::null()
}

#[repr(C)]
struct VariantRun {
    _opaque: [u8; 0],
}

type VariantCheck =
    unsafe extern "C" fn(*const VariantRun, *const c_char) -> bool;
type VariantAction = unsafe extern "C" fn(*mut VariantRun);

#[repr(C)]
struct VariantOps {
    prepare: unsafe extern "C" fn(*mut VariantRun) -> bool,
    has_pending: unsafe extern "C" fn(*const VariantRun) -> bool,
    query_next: unsafe extern "C" fn(
        *mut VariantRun,
        *mut *const *const c_char,
    ) -> c_int,
    canonical:
        unsafe extern "C" fn(*const VariantRun, *const c_char) -> *const c_char,
    deleted: VariantCheck,
    contains: VariantCheck,
    insert: unsafe extern "C" fn(*mut VariantRun, *const c_char),
    push: unsafe extern "C" fn(*mut VariantRun, *const c_char) -> bool,
    release_batch: VariantAction,
    release_frontier: VariantAction,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_expand_variants(
    run: *mut VariantRun,
    max_rounds: c_int,
    ops: &VariantOps,
) -> *const c_char {
    // SAFETY: C owns the run and both buffers. The batch lends SQL strings
    // until release; discovery lends canonical paths through the outer run.
    unsafe {
        if !(ops.prepare)(run) {
            return c"alloc".as_ptr();
        }
        let mut decline: *const c_char = std::ptr::null();
        let mut round = 0;
        while decline.is_null() && (ops.has_pending)(run) {
            if round == max_rounds {
                decline = c"variant_partner_rounds".as_ptr();
            } else {
                let mut partners = std::ptr::null();
                let count = (ops.query_next)(run, &mut partners);
                if count < 0 {
                    decline = c"variant_partner_query_failed".as_ptr();
                } else {
                    for index in 0..count {
                        let partner = *partners.add(index as usize);
                        let canonical = (ops.canonical)(run, partner);
                        if canonical.is_null() {
                            if !(ops.deleted)(run, partner) {
                                decline =
                                    c"variant_partner_not_discovered".as_ptr();
                                break;
                            }
                        } else if !(ops.contains)(run, canonical) {
                            (ops.insert)(run, canonical);
                            if !(ops.push)(run, canonical) {
                                decline = c"alloc".as_ptr();
                                break;
                            }
                        }
                    }
                }
            }
            (ops.release_batch)(run);
            round += 1;
        }
        (ops.release_frontier)(run);
        decline
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Trace {
        fail_query: Option<bool>,
        operations: Vec<&'static str>,
    }

    unsafe extern "C" fn pass(_: *mut SurfacePlan) -> *const c_char {
        std::ptr::null()
    }

    unsafe extern "C" fn release_index(state: *mut SurfacePlan) {
        // SAFETY: the test lends its live trace through each callback.
        unsafe { (*state.cast::<Trace>()).operations.push("release_index") }
    }

    unsafe extern "C" fn query(
        state: *mut SurfacePlan,
        body_only: bool,
    ) -> bool {
        // SAFETY: the test lends its live trace through each callback.
        let trace = unsafe { &mut *state.cast::<Trace>() };
        trace
            .operations
            .push(if body_only { "body" } else { "surface" });
        trace.fail_query != Some(body_only)
    }

    unsafe extern "C" fn release_targets(state: *mut SurfacePlan) {
        // SAFETY: the test lends its live trace through each callback.
        unsafe { (*state.cast::<Trace>()).operations.push("release_targets") }
    }

    unsafe extern "C" fn deleted_scope_changed(
        state: *const SurfacePlan,
    ) -> bool {
        // SAFETY: the test lends its live trace through each callback.
        unsafe {
            (*state.cast::<Trace>()).operations.last()
                == Some(&"release_targets")
        }
    }

    #[test]
    fn dependent_queries_precede_deleted_scope_decline() {
        let ops = SurfaceOps {
            load_stored: pass,
            load_doc_links: pass,
            index_rows: pass,
            probe: pass,
            partition_targets: pass,
            release_row_index: release_index,
            query_dependents: query,
            release_targets,
            deleted_doc_scope_changed: deleted_scope_changed,
        };
        for fail_query in [Some(false), Some(true), None] {
            let mut trace = Trace {
                fail_query,
                operations: Vec::new(),
            };
            // SAFETY: the trace and callback table stay live for the call.
            let decline = unsafe {
                mori_closure_probe_surfaces_and_dependents(
                    (&raw mut trace).cast(),
                    &ops,
                )
            };
            let expected = if fail_query.is_some() {
                c"dependent_query_failed"
            } else {
                c"doc_scope_changed"
            };
            // SAFETY: all expected declines return static, terminated reasons.
            assert!(!decline.is_null());
            assert_eq!(unsafe { CStr::from_ptr(decline) }, expected);
            if fail_query == Some(false) {
                assert_eq!(
                    trace.operations,
                    ["release_index", "surface", "release_targets"]
                );
            } else {
                assert_eq!(
                    trace.operations,
                    ["release_index", "surface", "body", "release_targets"]
                );
            }
        }
    }
}
