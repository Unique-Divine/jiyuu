use super::store_architecture::package;
use super::store_rows::Text;
use crate::ffi_output::c_str;
use std::{cell::Cell, ffi::CStr};

thread_local! {
 static PACKAGE:Cell<[u8;256]>=const{Cell::new([0;256])};
 static TOP:Cell<[u8;256]>=const{Cell::new([0;256])};
}

fn package_name(qn: &CStr, top: bool) -> Text {
    let name = package(qn.to_bytes(), top);
    if name.is_empty() {
        return c_str(c"");
    }
    let key = if top { &TOP } else { &PACKAGE };
    key.with(|cell| {
        let mut buf = [0; 256];
        buf[..name.len()].copy_from_slice(name);
        cell.set(buf);
        // SAFETY: Each helper has its own thread-local, NUL-terminated
        // buffer. C borrows the name until the helper's next call.
        unsafe { c_str(CStr::from_ptr(cell.as_ptr().cast())) }
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_qn_to_package(qn: Text) -> Text {
    if qn.is_null() {
        return c_str(c"");
    }
    // SAFETY: qn is borrowed for the duration of the call.
    package_name(unsafe { CStr::from_ptr(qn) }, false)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_qn_to_top_package(qn: Text) -> Text {
    if qn.is_null() {
        return c_str(c"");
    }
    // SAFETY: qn is borrowed for the duration of the call.
    package_name(unsafe { CStr::from_ptr(qn) }, true)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_is_test_file_path(path: Text) -> bool {
    // SAFETY: Non-null file paths are terminated and live through the call.
    !path.is_null()
        && super::store_architecture::test_file(
            unsafe { CStr::from_ptr(path) }.to_bytes(),
        )
}

use super::store_architecture::{Info, Source};
use super::store_param::Param;
use super::store_schema::Scope;
use crate::ffi_output::{write, written};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CString, c_void},
    ptr, slice,
};
type Store = *mut c_void;
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn store_set_error_sqlite(s: Store, op: Text);
    fn cbm_alloc(class: i32, size: usize) -> *mut c_void;
    fn cbm_free(class: i32, ptr: *mut c_void);
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct Counted<const N: usize, const M: usize> {
    pub(crate) names: [Text; N],
    pub(crate) counts: [i32; M],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Strings {
    pub(crate) items: *mut Text,
    pub(crate) n: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Cluster {
    pub(crate) id: i32,
    pub(crate) label: Text,
    pub(crate) members: i32,
    pub(crate) cohesion: f64,
    pub(crate) top: Strings,
    pub(crate) packages: Strings,
    pub(crate) kinds: Strings,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Output {
    pub(crate) languages: *mut Counted<1, 1>,
    pub(crate) packages: *mut Counted<1, 3>,
    pub(crate) entries: *mut Counted<3, 0>,
    pub(crate) routes: *mut Counted<3, 0>,
    pub(crate) hotspots: *mut Counted<2, 1>,
    pub(crate) boundaries: *mut Counted<2, 1>,
    pub(crate) services: *mut Counted<3, 1>,
    pub(crate) layers: *mut Counted<3, 0>,
    pub(crate) clusters: *mut Cluster,
    pub(crate) tree: *mut Counted<2, 1>,
    pub(crate) counts: [i32; 10],
}

fn string(v: Vec<u8>) -> Text {
    let Ok(s) = CString::new(v) else {
        return ptr::null();
    };
    // SAFETY: The native result owns this copy through architecture_free.
    unsafe { libc::strdup(c_str(&s)) }
}
fn table<T: Copy, U>(
    items: Vec<U>,
    count: &mut i32,
    convert: impl Fn(U) -> T,
) -> *mut T {
    *count = 0;
    if items.is_empty() {
        return ptr::null_mut();
    }
    // SAFETY: Allocate a slot per converted item before transferring its strings.
    unsafe {
        let rows = libc::calloc(items.len(), size_of::<T>()).cast::<T>();
        if !rows.is_null() {
            for (i, item) in items.into_iter().enumerate() {
                write(rows.add(i), convert(item));
                *count += 1;
            }
        }
        rows
    }
}
fn strings(items: Vec<Vec<u8>>) -> Strings {
    let mut n = 0;
    let items = table(items, &mut n, string);
    Strings { items, n }
}
fn triple(row: [Option<Vec<u8>>; 3]) -> Counted<3, 0> {
    Counted {
        names: row.map(|s| s.map_or(ptr::null(), string)),
        counts: [],
    }
}
fn pair((a, b, n): (Vec<u8>, Vec<u8>, i32)) -> Counted<2, 1> {
    Counted {
        names: [string(a), string(b)],
        counts: [n],
    }
}
fn export(info: Info) -> Output {
    let mut counts = [0; 10];
    Output {
        languages: table(info.languages, &mut counts[0], |(s, n)| Counted {
            names: [string(s)],
            counts: [n],
        }),
        packages: table(info.packages, &mut counts[1], |(s, n, i, o)| Counted {
            names: [string(s)],
            counts: [n, i, o],
        }),
        entries: table(info.entries, &mut counts[2], triple),
        routes: table(info.routes, &mut counts[3], triple),
        hotspots: table(info.hotspots, &mut counts[4], pair),
        boundaries: table(info.boundaries, &mut counts[5], pair),
        services: ptr::null_mut(),
        layers: table(info.layers, &mut counts[7], triple),
        clusters: table(info.clusters, &mut counts[8], |c| Cluster {
            id: c.id,
            label: string(c.label),
            members: c.members,
            cohesion: c.cohesion,
            top: strings(c.top),
            packages: strings(c.packages),
            kinds: strings(vec![b"CALLS".to_vec()]),
        }),
        tree: table(info.tree, &mut counts[9], pair),
        counts,
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_get_architecture(
    s: Store,
    project: Text,
    path: Text,
    aspects: *const Text,
    n: i32,
    out: *mut Output,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The store, path, project and n aspect names are lent for this
    // request. Neither the rusqlite wrapper nor borrowed strings escape.
    unsafe {
        write(out, Output::default());
        let raw = cbm_store_get_db(s);
        if raw.is_null() {
            return -1;
        }
        let Ok(db) = Connection::from_handle(raw) else {
            return -1;
        };
        let project = if project.is_null() {
            Param::Null
        } else {
            Param::Text(CStr::from_ptr(project).to_bytes())
        };
        let scope = if path.is_null() {
            None
        } else {
            Scope::new(CStr::from_ptr(path).to_bytes())
        };
        let source = Source {
            db: &db,
            project,
            scope,
        };
        let names = if aspects.is_null() || n <= 0 {
            Vec::new()
        } else {
            slice::from_raw_parts(aspects, n as usize)
                .iter()
                .filter(|p| !p.is_null())
                .map(|&p| CStr::from_ptr(p).to_bytes())
                .collect()
        };
        let mut info = Info::default();
        let status = source.read(&names, &mut info, |msg| {
            store_set_error_sqlite(s, c_str(msg))
        });
        if let Err(msg) = status {
            store_set_error_sqlite(s, c_str(msg));
        }
        write(out, export(info));
        if status.is_ok() { 0 } else { -1 }
    }
}

unsafe fn clear<const N: usize, const M: usize>(
    rows: *mut Counted<N, M>,
    n: i32,
) {
    // SAFETY: Each table owns exactly n initialized rows of native strings.
    unsafe {
        for i in 0..n {
            for name in (*rows.add(i as usize)).names {
                libc::free(name.cast_mut().cast());
            }
        }
        libc::free(rows.cast());
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_architecture_free(p: *mut Output) {
    // SAFETY: The caller returns all fields together. The final reset permits
    // cleanup after a partial result and leaves an empty output.
    unsafe {
        let Some(o) = p.as_mut() else { return };
        let n = o.counts;
        clear(o.languages, n[0]);
        clear(o.packages, n[1]);
        clear(o.entries, n[2]);
        clear(o.routes, n[3]);
        clear(o.hotspots, n[4]);
        clear(o.boundaries, n[5]);
        clear(o.services, n[6]);
        clear(o.layers, n[7]);
        for i in 0..n[8] {
            let c = &*o.clusters.add(i as usize);
            libc::free(c.label.cast_mut().cast());
            for list in [c.top, c.packages, c.kinds] {
                for j in 0..list.n {
                    libc::free((*list.items.add(j as usize)).cast_mut().cast());
                }
                libc::free(list.items.cast());
            }
        }
        libc::free(o.clusters.cast());
        clear(o.tree, n[9]);
        write(o, Output::default());
    }
}

use crate::leiden::Edge;
#[repr(C)]
#[derive(Clone, Copy)]
struct Community {
    node: i64,
    id: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_leiden(
    nodes: *const i64,
    n: i32,
    edges: *const Edge,
    m: i32,
    resolution: f64,
    out: *mut *mut Community,
    count: *mut i32,
) -> i32 {
    if out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: The caller lends n IDs and m edges, and transfers the result
    // array back via cbm_leiden_free. Class zero is CBM_MEM_CLASS_OTHER.
    unsafe {
        if n <= 0 {
            write(out, ptr::null_mut());
            write(count, 0);
            return 0;
        }
        if nodes.is_null() || m > 0 && edges.is_null() {
            return -1;
        }
        let Some(size) = (n as usize).checked_mul(size_of::<Community>()) else {
            return -1;
        };
        let rows = cbm_alloc(0, size).cast::<Community>();
        if rows.is_null() {
            return -1;
        }
        let nodes = slice::from_raw_parts(nodes, n as usize);
        let edges = if m > 0 {
            slice::from_raw_parts(edges, m as usize)
        } else {
            &[]
        };
        let labels = crate::leiden::partition(nodes, edges, resolution);
        for (i, &node) in nodes.iter().enumerate() {
            rows.add(i).write(Community {
                node,
                id: labels.as_ref().map_or(i, |v| v[i]) as i32,
            });
        }
        written(rows, n as usize);
        write(out, rows);
        write(count, n);
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_louvain(
    nodes: *const i64,
    n: i32,
    edges: *const Edge,
    m: i32,
    out: *mut *mut Community,
    count: *mut i32,
) -> i32 {
    // SAFETY: This compatibility entry point uses Leiden at unit resolution.
    unsafe { cbm_leiden(nodes, n, edges, m, 1., out, count) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_leiden_free(rows: *mut Community) {
    // SAFETY: This is the original CBM_MEM_CLASS_OTHER buffer from cbm_leiden.
    unsafe { cbm_free(0, rows.cast()) }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "arch_test.rs"]
mod store_arch;
