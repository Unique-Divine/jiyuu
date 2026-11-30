//! Resolve using targets and publish outer scope indexes before their children.

use super::super::scope::{Region, Using, UsingIndex};
use super::super::{MAX_SEGMENTS, Segment, path as parse_path};
use super::{
    AMBIGUOUS, Context, File, Lookup, NONE, PATH_NAMESPACE, PATH_RESULT,
    PATH_TYPE, UNRESOLVED, Unit, borrowed,
};
use crate::ffi_output;
use std::ffi::{CStr, c_int, c_void};
use std::mem::MaybeUninit;
use std::{ptr, slice};

const AMBIGUOUS_ENTITY: c_int = -2;

#[repr(C)]
struct UnitScope {
    group: c_int,
    usings: *mut Using,
    count: c_int,
    open: *mut bool,
    index: *mut UsingIndex,
}

#[repr(C)]
struct FileScope {
    regions: *mut Region,
    count: c_int,
    usings: *mut Using,
}

#[repr(C)]
struct UsingApi {
    unit: Option<unsafe extern "C" fn(*mut c_void, c_int) -> UnitScope>,
    file: Option<unsafe extern "C" fn(*mut c_void, c_int) -> FileScope>,
    open_namespace: unsafe extern "C" fn(*const c_void, c_int) -> bool,
    index_scope: unsafe extern "C" fn(
        *mut c_void,
        *const Using,
        c_int,
        *mut UsingIndex,
    ) -> bool,
    memo_start: unsafe extern "C" fn(*mut c_void),
    memo_finish: unsafe extern "C" fn(*mut c_void),
}

#[repr(C)]
struct Inputs {
    index: *mut c_void,
    work: *mut c_void,
    files: c_int,
    units: c_int,
    file_rows: *const File,
    unit_rows: *mut Unit,
    memo: *mut c_void,
}

struct Resolver<'a> {
    api: &'a UsingApi,
    lookup: &'a Lookup,
    input: &'a Inputs,
}

fn written_name(
    bytes: &[u8],
    segments: &mut [MaybeUninit<Segment>; MAX_SEGMENTS],
) -> Option<(usize, bool)> {
    let global = bytes.strip_prefix(b"global::");
    let count = parse_path(global.unwrap_or(bytes), |i, segment| {
        segments[i].write(segment);
    })?;
    // SAFETY: Only the parsed prefix is passed to native lookup callbacks.
    unsafe { ffi_output::written(segments.as_ptr(), count) };
    Some((count, global.is_some()))
}

impl Resolver<'_> {
    fn target(&self, directive: *mut Using, context: &Context) {
        // SAFETY: The input is an initialized directive owned by this build.
        let (name, kind) = unsafe {
            (*directive).namespace = NONE;
            (*directive).entity = NONE;
            (CStr::from_ptr((*directive).target), (*directive).kind)
        };
        let mut segments =
            [const { MaybeUninit::<Segment>::uninit() }; MAX_SEGMENTS];
        let Some((count, global)) = written_name(name.to_bytes(), &mut segments)
        else {
            return;
        };
        // SAFETY: On success the parser initializes exactly the returned prefix.
        let segments =
            unsafe { slice::from_raw_parts(segments.as_ptr().cast(), count) };
        let mut at = *context;
        at.global |= global;
        borrowed(&at);
        let path = self.lookup.resolve_path(&at, segments, false);
        unsafe {
            if path.status == PATH_NAMESPACE && kind != b's' {
                (*directive).namespace = path.namespace;
            } else if path.status == PATH_TYPE && kind != b'n' {
                (*directive).entity = path.entity;
                (*directive).joined = path.joined;
            } else if path.status == PATH_RESULT
                && path.resolution.status == UNRESOLVED
                && path.resolution.reason == AMBIGUOUS
                && kind != b'n'
            {
                (*directive).entity = AMBIGUOUS_ENTITY;
            }
        }
    }

    fn opens(&self, directive: &Using) -> bool {
        if directive.kind == b'n' {
            return directive.namespace < 0
                || unsafe {
                    (self.api.open_namespace)(
                        self.input.index,
                        directive.namespace,
                    )
                };
        }
        directive.kind == b's' && directive.entity == NONE
    }

    fn unit_scope(&self, id: c_int) -> UnitScope {
        if let Some(unit) = self.api.unit {
            return unsafe { unit(self.input.index, id) };
        }
        // SAFETY: The build owns each live unit row and its directive index.
        unsafe {
            let row = self.input.unit_rows.add(id as usize);
            UnitScope {
                group: (*row).group,
                usings: (*row).usings,
                count: (*row).using_count,
                open: &raw mut (*row).open,
                index: &raw mut (*row).using_index,
            }
        }
    }

    fn unit(&self, id: c_int) -> bool {
        let unit = self.unit_scope(id);
        let context = Context {
            index: self.input.index,
            file_index: 0,
            file: ptr::null(),
            enclosing_type: NONE,
            member: NONE,
            region: 0,
            unit: id,
            group: unit.group,
            product: false,
            global: true,
            skip_region: NONE,
            passed_over: ptr::null_mut(),
            memo: ptr::null_mut(),
        };
        borrowed(&context);
        for i in 0..unit.count as usize {
            // SAFETY: Unit directives and their open flag live in the index.
            unsafe {
                let directive = unit.usings.add(i);
                self.target(directive, &context);
                *unit.open = *unit.open || self.opens(&*directive);
            }
        }
        unsafe {
            ffi_output::written(unit.usings, unit.count as usize);
            (self.api.index_scope)(
                self.input.index,
                unit.usings,
                unit.count,
                unit.index,
            )
        }
    }

    fn file_context(&self, id: c_int, region: c_int) -> Context {
        let input = self.input;
        // SAFETY: The file and its unit belong to the live using index build.
        let mut context = unsafe {
            Context::at(
                input.index,
                input.file_rows.add(id as usize),
                input.unit_rows,
                id,
                region,
                NONE,
            )
        };
        context.product = false;
        context.global = region == 0;
        context.skip_region = region;
        context.memo = input.memo;
        context
    }

    fn file_scope(&self, id: c_int) -> FileScope {
        if let Some(file) = self.api.file {
            return unsafe { file(self.input.index, id) };
        }
        // SAFETY: The build provides the live file row for this ID.
        let row = unsafe { &*self.input.file_rows.add(id as usize) };
        FileScope {
            regions: row.regions,
            count: row.region_count,
            usings: row.usings,
        }
    }

    fn file(&self, id: c_int) -> bool {
        let file = self.file_scope(id);
        for i in 0..file.count as usize {
            // SAFETY: The file stores initialized regions in ancestor order.
            let region = unsafe { file.regions.add(i) };
            let (lo, hi) =
                unsafe { ((*region).using_start, (*region).using_end) };
            for j in lo..hi {
                let context = self.file_context(id, i as c_int);
                self.target(unsafe { file.usings.add(j as usize) }, &context);
            }
            let usings = if lo < hi {
                unsafe { file.usings.add(lo as usize) }
            } else {
                ptr::null()
            };
            let using_index = unsafe { &raw mut (*region).index };
            if !unsafe {
                if !usings.is_null() {
                    ffi_output::written(usings, (hi - lo) as usize);
                }
                (self.api.index_scope)(
                    self.input.index,
                    usings,
                    hi - lo,
                    using_index,
                )
            } {
                return false;
            }
        }
        for i in 0..file.count as usize {
            let region = unsafe { file.regions.add(i) };
            let (parent, lo, hi) = unsafe {
                ((*region).parent, (*region).using_start, (*region).using_end)
            };
            let inherited =
                i > 0 && unsafe { (*file.regions.add(parent as usize)).open };
            let open = inherited
                || (lo..hi).any(|j| unsafe {
                    self.opens(&*file.usings.add(j as usize))
                });
            unsafe { (*region).open = open };
        }
        unsafe { ffi_output::written(file.regions, file.count as usize) };
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_resolve_usings(
    api: *const UsingApi,
    lookup: *const Lookup,
    input: *const Inputs,
) -> bool {
    // SAFETY: The caller owns the complete index, existing lookup callbacks and memo storage.
    let (api, lookup, input) = unsafe { (&*api, &*lookup, &*input) };
    let resolver = Resolver { api, lookup, input };
    if !(0..input.units).all(|id| resolver.unit(id)) {
        return false;
    }
    unsafe { (api.memo_start)(input.work) };
    let ok = (0..input.files).all(|id| resolver.file(id));
    unsafe { (api.memo_finish)(input.work) };
    ok
}

impl Lookup {
    pub(in crate::csharp_doc_links) fn resolve_base(
        &self,
        context: &Context,
        name: &[u8],
    ) -> c_int {
        let mut segments =
            [const { MaybeUninit::<Segment>::uninit() }; MAX_SEGMENTS];
        let Some((count, global)) = written_name(name, &mut segments) else {
            return NONE;
        };
        let segments =
            unsafe { slice::from_raw_parts(segments.as_ptr().cast(), count) };
        let at = Context { global, ..*context };
        borrowed(&at);
        let target = self.resolve_path(&at, segments, false);
        if target.status == PATH_TYPE {
            target.entity
        } else {
            NONE
        }
    }
}
