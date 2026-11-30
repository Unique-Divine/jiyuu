//! The Cargo.toml subset used by the Rust cross-file resolver.

use crate::native_type_registry::{Arena, cbm_arena_alloc};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, null};
use std::slice;

const MAX_DEPS: usize = 256;
const MAX_MEMBERS: usize = 64;

#[repr(C)]
struct CargoDep {
    name: *const c_char,
    path: *const c_char,
}

#[repr(C)]
pub(super) struct CargoMember {
    member_name: *const c_char,
    member_path: *const c_char,
}

#[repr(C)]
pub(super) struct CargoManifest {
    package_name: *const c_char,
    package_version: *const c_char,
    is_workspace_root: bool,
    deps: [CargoDep; MAX_DEPS],
    dep_count: c_int,
    members: [CargoMember; MAX_MEMBERS],
    member_count: c_int,
}

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

struct ManifestText<'a>(&'a [u8]);

impl<'a> ManifestText<'a> {
    fn at(&self, byte: u8) -> bool {
        self.0.first() == Some(&byte)
    }

    fn eat(&mut self, byte: u8) -> bool {
        if !self.at(byte) {
            return false;
        }
        self.0 = &self.0[1..];
        true
    }

    fn take_while(&mut self, predicate: impl FnMut(&u8) -> bool) -> &'a [u8] {
        let end = self.0.iter().copied().take_while(predicate).count();
        let (value, rest) = self.0.split_at(end);
        self.0 = rest;
        value
    }

    fn skip_space_and_comments(&mut self) {
        loop {
            self.take_while(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'));
            if !self.eat(b'#') {
                break;
            }
            self.take_while(|&byte| byte != b'\n');
        }
    }

    fn quoted(&mut self, quote: u8) -> Option<&'a [u8]> {
        if !self.eat(quote) {
            return None;
        }
        let start = self.0;
        let mut end = 0;
        while end < start.len() && start[end] != quote {
            end += if start[end] == b'\\' && end + 1 < start.len() {
                2
            } else {
                1
            };
        }
        self.0 = &start[end..];
        self.eat(quote);
        Some(&start[..end])
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        self.quoted(b'"').or_else(|| self.quoted(b'\''))
    }

    fn key(&mut self) -> Option<&'a [u8]> {
        if let Some(key) = self.quoted(b'"') {
            return Some(key);
        }
        let key = self.take_while(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
        });
        (!key.is_empty()).then_some(key)
    }

    fn assignment(&mut self) -> Option<&'a [u8]> {
        let key = self.key();
        self.skip_space_and_comments();
        if self.eat(b'=') {
            self.skip_space_and_comments();
        }
        key
    }

    fn section(&mut self) -> &'a [u8] {
        let array_of_tables = self.eat(b'[');
        let name = self.take_while(|&byte| byte != b']');
        self.eat(b']');
        if array_of_tables {
            self.eat(b']');
        }
        c_prefix(name)
    }

    fn skip_value(&mut self) {
        self.skip_space_and_comments();
        match self.0.first() {
            Some(b'"' | b'\'') => {
                self.string();
            }
            Some(&open @ (b'[' | b'{')) => {
                let close = if open == b'[' { b']' } else { b'}' };
                self.eat(open);
                let mut depth = 1;
                while let Some(&byte) = self.0.first() {
                    if byte == b'#' {
                        self.skip_space_and_comments();
                        continue;
                    }
                    if self.string().is_some() {
                        continue;
                    }
                    self.eat(byte);
                    if byte == open {
                        depth += 1;
                    } else if byte == close {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
            }
            _ => {
                self.take_while(|byte| !matches!(byte, b'\n' | b'#'));
            }
        }
    }

    fn dependency_path(&mut self) -> Option<&'a [u8]> {
        if !self.eat(b'{') {
            self.skip_value();
            return None;
        }
        let mut path = None;
        loop {
            self.skip_space_and_comments();
            if self.0.is_empty() || self.eat(b'}') {
                return path;
            }
            if self.eat(b',') {
                continue;
            }
            if self.assignment().map(c_prefix) == Some(b"path") {
                path = self.string().or(path);
            } else {
                self.skip_value();
            }
        }
    }
}

fn c_prefix(bytes: &[u8]) -> &[u8] {
    bytes.split(|&byte| byte == 0).next().unwrap_or_default()
}

struct Output<'a> {
    arena: *mut Arena,
    manifest: &'a mut CargoManifest,
}

impl Output<'_> {
    fn copy(&self, bytes: &[u8]) -> *const c_char {
        // SAFETY: The caller lends the live arena. On success, the allocation
        // is disjoint from the input and has room for the trailing NUL.
        unsafe {
            let dst = cbm_arena_alloc(self.arena, bytes.len() + 1).cast::<u8>();
            if !dst.is_null() {
                ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                dst.add(bytes.len()).write(0);
                cbm_ffi_mark_written(dst.cast(), bytes.len() + 1);
            }
            dst.cast()
        }
    }

    fn add_dependency(&mut self, name: &[u8], path: Option<&[u8]>) {
        let index = self.manifest.dep_count as usize;
        if index < MAX_DEPS {
            let name = self.copy(name);
            let path = path.map_or(null(), |path| self.copy(path));
            if !name.is_null() {
                self.manifest.deps[index] = CargoDep { name, path };
                self.manifest.dep_count += 1;
            }
        }
    }

    fn add_member(&mut self, path: &[u8]) {
        let index = self.manifest.member_count as usize;
        if index < MAX_MEMBERS {
            let member_path = self.copy(path);
            if !member_path.is_null() {
                let name_start = c_prefix(path)
                    .iter()
                    .rposition(|&byte| byte == b'/')
                    .map_or(0, |slash| slash + 1);
                self.manifest.members[index] = CargoMember {
                    // SAFETY: The offset is at most the length of the copied path.
                    member_name: unsafe { member_path.add(name_start) },
                    member_path,
                };
                self.manifest.member_count += 1;
            }
        }
    }

    fn package_entry(&mut self, text: &mut ManifestText<'_>) {
        match text.assignment().map(c_prefix) {
            Some(b"name") => {
                if let Some(name) = text.string() {
                    self.manifest.package_name = self.copy(name);
                }
            }
            Some(b"version") => {
                if let Some(version) = text.string() {
                    self.manifest.package_version = self.copy(version);
                }
            }
            _ => text.skip_value(),
        }
    }

    fn workspace_entry(&mut self, text: &mut ManifestText<'_>) {
        self.manifest.is_workspace_root = true;
        let key = text.assignment().map(c_prefix);
        let value = text.0;
        if key != Some(b"members") || !text.eat(b'[') {
            text.skip_value();
            return;
        }
        while !text.0.is_empty() && !text.at(b']') {
            text.skip_space_and_comments();
            if let Some(path) = text.string() {
                self.add_member(path);
            } else if !text.at(b',') && !text.at(b']') && !text.0.is_empty() {
                text.0 = value;
                text.skip_value();
                return;
            }
            text.skip_space_and_comments();
            text.eat(b',');
            text.skip_space_and_comments();
        }
        text.eat(b']');
    }

    fn parse(&mut self, mut text: ManifestText<'_>) {
        let mut section = b"package".as_slice();
        loop {
            text.skip_space_and_comments();
            if text.0.is_empty() {
                break;
            }
            if text.eat(b'[') {
                section = text.section();
                continue;
            }
            match section {
                b"package" => self.package_entry(&mut text),
                b"workspace" => self.workspace_entry(&mut text),
                b"dependencies"
                | b"dev-dependencies"
                | b"build-dependencies"
                | b"workspace.dependencies" => {
                    let key = text.assignment();
                    let path = text.dependency_path();
                    if let Some(key) = key {
                        self.add_dependency(key, path);
                    }
                }
                _ => {
                    text.take_while(|byte| !matches!(byte, b'\n' | b'['));
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cargo_parse(
    arena: *mut Arena,
    src: *const c_char,
    src_len: c_int,
    out: *mut CargoManifest,
) {
    if arena.is_null() || src.is_null() || out.is_null() {
        return;
    }
    // SAFETY: The caller supplies a live arena, readable input extending to
    // src_len or its NUL terminator, and a writable, disjoint CBMCargoManifest.
    unsafe {
        ptr::write_bytes(out, 0, 1);
        let bytes = if src_len > 0 {
            slice::from_raw_parts(src.cast(), src_len as usize)
        } else {
            CStr::from_ptr(src).to_bytes()
        };
        let mut output = Output {
            arena,
            manifest: &mut *out,
        };
        output.parse(ManifestText(bytes));
        cbm_ffi_mark_written(out.cast(), size_of::<CargoManifest>());
    }
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_cargo_find_member(
    manifest: *const CargoManifest,
    name: *const c_char,
) -> *const CargoMember {
    // SAFETY: The caller supplies a parsed manifest and a NUL-terminated
    // name, or null. Each populated name is valid for the manifest's lifetime.
    unsafe {
        let Some(manifest) = manifest.as_ref() else {
            return null();
        };
        if name.is_null() {
            return null();
        }
        let name = CStr::from_ptr(name);
        manifest
            .members
            .iter()
            .take(manifest.member_count.max(0) as usize)
            .find(|member| {
                !member.member_name.is_null()
                    && CStr::from_ptr(member.member_name) == name
            })
            .map_or(null(), ptr::from_ref)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cargo_is_known_dep(
    manifest: *const CargoManifest,
    head: *const c_char,
) -> bool {
    // SAFETY: The caller supplies a parsed manifest and a NUL-terminated
    // head, or null. Each populated name is valid for the manifest's lifetime.
    unsafe {
        let Some(parsed) = manifest.as_ref() else {
            return false;
        };
        if head.is_null() {
            return false;
        }
        let name = CStr::from_ptr(head);
        parsed
            .deps
            .iter()
            .take(parsed.dep_count.max(0) as usize)
            .any(|dep| !dep.name.is_null() && CStr::from_ptr(dep.name) == name)
            || !cbm_cargo_find_member(manifest, head).is_null()
    }
}
