//! Whether an absolute Windows command path read from a config still names a
//! file. Line-for-line port of `cbm_json_mcp_probe_windows_command_path`;
//! not compiled or run off Windows.

use std::ffi::c_void;
use std::ptr;

use super::mcp_command_path_probe_safe;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Availability {
    Unknown,
    Present,
    Missing,
}

type Handle = *mut c_void;

const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
const MAX_PATH: usize = 260;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;
const FILE_TYPE_DISK: u32 = 1;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_SHARE_READ: u32 = 1;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_NAME_NORMALIZED: u32 = 0;
const VOLUME_NAME_DOS: u32 = 0;
const ERROR_SUCCESS: u32 = 0;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileTime {
    low: u32,
    high: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileInformation {
    attributes: u32,
    creation: FileTime,
    access: FileTime,
    write: FileTime,
    volume: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *const c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetFileType(handle: Handle) -> u32;
    fn GetFileInformationByHandle(
        handle: Handle,
        information: *mut FileInformation,
    ) -> i32;
    fn GetFinalPathNameByHandleW(
        handle: Handle,
        path: *mut u16,
        capacity: u32,
        flags: u32,
    ) -> u32;
}

const BACKSLASH: u16 = b'\\' as u16;

fn character_forbidden(character: u16) -> bool {
    character < u16::from(b' ')
        || [b':', b'*', b'?', b'"', b'<', b'>', b'|']
            .iter()
            .any(|&forbidden| character == u16::from(forbidden))
}

// `X:\` followed by components with no reserved character, no `.` or `..`,
// and no trailing dot or space.
fn path_syntax_valid(path: &[u16]) -> bool {
    let length = path.len();
    let ascii_drive = path.first().is_some_and(|&c| {
        u8::try_from(c).is_ok_and(|c| c.is_ascii_alphabetic())
    });
    if length < 3
        || !ascii_drive
        || path[1] != u16::from(b':')
        || path[2] != BACKSLASH
    {
        return false;
    }
    let mut component_start = 3;
    for index in component_start..=length {
        if index < length && path[index] != BACKSLASH {
            if character_forbidden(path[index]) {
                return false;
            }
            continue;
        }
        if index == component_start {
            return length == 3 && index == length;
        }
        let component = &path[component_start..index];
        let dot = u16::from(b'.');
        let last = component[component.len() - 1];
        if component == [dot]
            || component == [dot, dot]
            || last == dot
            || last == u16::from(b' ')
        {
            return false;
        }
        component_start = index + 1;
    }
    true
}

// The path in UTF-16 with backslash separators and no terminator, or `None`
// when it is longer than MAX_PATH or not a plain drive path.
fn wide_path(path: &str) -> Option<Vec<u16>> {
    let mut wide: Vec<u16> = path.encode_utf16().collect();
    if wide.is_empty() || wide.len() + 1 > MAX_PATH || wide.contains(&0) {
        return None;
    }
    for character in &mut wide {
        if *character == u16::from(b'/') {
            *character = BACKSLASH;
        }
    }
    path_syntax_valid(&wide).then_some(wide)
}

fn terminated(path: &[u16]) -> Vec<u16> {
    path.iter().copied().chain([0]).collect()
}

// A disk file or directory that is not a reparse point and whose final path
// is on the expected drive letter.
fn handle_is_local(
    handle: Handle,
    expected_drive: u16,
) -> Option<FileInformation> {
    let mut information = FileInformation::default();
    // SAFETY: the handle is checked before use and `information` is writable.
    unsafe {
        if handle == INVALID_HANDLE_VALUE
            || GetFileType(handle) != FILE_TYPE_DISK
            || GetFileInformationByHandle(handle, &mut information) == 0
            || information.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return None;
        }
    }
    let flags = FILE_NAME_NORMALIZED | VOLUME_NAME_DOS;
    // SAFETY: a zero capacity asks only for the required length.
    let capacity =
        unsafe { GetFinalPathNameByHandleW(handle, ptr::null_mut(), 0, flags) };
    if !(8..=32768).contains(&capacity) {
        return None;
    }
    let mut resolved = vec![0u16; capacity as usize];
    // SAFETY: `resolved` holds `capacity` writable elements.
    let length = unsafe {
        GetFinalPathNameByHandleW(handle, resolved.as_mut_ptr(), capacity, flags)
    };
    let upper = |c: u16| {
        u8::try_from(c).map_or(c, |c| u16::from(c.to_ascii_uppercase()))
    };
    let prefix: [u16; 4] = [BACKSLASH, BACKSLASH, u16::from(b'?'), BACKSLASH];
    let valid = length >= 7
        && length < capacity
        && resolved[..4] == prefix
        && resolved[5] == u16::from(b':')
        && resolved[6] == BACKSLASH
        && upper(resolved[4]) == upper(expected_drive);
    valid.then_some(information)
}

fn open(path: &[u16]) -> Handle {
    // SAFETY: `path` is NUL-terminated. The handle opens the entry itself,
    // never a reparse target, and denies write and delete sharing.
    unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    }
}

fn close(handle: Handle) {
    // SAFETY: the handle came from CreateFileW and is closed once.
    unsafe { CloseHandle(handle) };
}

fn probe(path: &str) -> Availability {
    let Some(wide) = wide_path(path) else {
        return Availability::Unknown;
    };
    let volume_root = [wide[0], u16::from(b':'), BACKSLASH, 0];
    // SAFETY: `volume_root` is NUL-terminated.
    let drive_type = unsafe { GetDriveTypeW(volume_root.as_ptr()) };
    if drive_type != DRIVE_FIXED && drive_type != DRIVE_RAMDISK {
        return Availability::Unknown;
    }
    let length = wide.len();
    if length == 3 {
        return Availability::Present;
    }

    // Keep every checked ancestor open, without write or delete sharing,
    // until the answer is known. Otherwise a concurrent writer could swap a
    // checked directory for a junction and send the next open to SMB.
    let root = open(&volume_root);
    let root_is_directory =
        handle_is_local(root, wide[0]).is_some_and(|information| {
            information.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        });
    if !root_is_directory {
        if root != INVALID_HANDLE_VALUE {
            close(root);
        }
        return Availability::Unknown;
    }
    let mut handles = vec![root];
    let mut availability = Availability::Unknown;

    for index in 3..=length {
        if index < length && wide[index] != BACKSLASH {
            continue;
        }
        let final_component = index == length;
        let component = open(&terminated(&wide[..index]));
        let error = if component == INVALID_HANDLE_VALUE {
            // SAFETY: reads the calling thread's last error code.
            unsafe { GetLastError() }
        } else {
            ERROR_SUCCESS
        };
        let information = handle_is_local(component, wide[0]);
        if information.is_some() {
            handles.push(component);
        } else if component != INVALID_HANDLE_VALUE {
            close(component);
        }

        if error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND {
            availability = Availability::Missing;
            break;
        }
        let directory = information.is_some_and(|information| {
            information.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        });
        if error != ERROR_SUCCESS
            || information.is_none()
            || (!final_component && !directory)
        {
            break;
        }
        if final_component {
            availability = Availability::Present;
            break;
        }
    }
    for handle in handles {
        close(handle);
    }
    availability
}

/// `cbm_json_mcp_command_availability`: `Missing` only for a concrete
/// fixed-drive path that the local walk reports absent. Bare, relative and
/// templated commands and filesystem errors stay `Unknown`.
pub(super) fn command_availability(command: &str) -> Availability {
    if !mcp_command_path_probe_safe(command, true)
        || command.contains(['$', '%'])
    {
        return Availability::Unknown;
    }
    let availability = probe(command);
    if availability != Availability::Missing {
        return availability;
    }
    let basename = command.rsplit(['/', '\\']).next().unwrap_or(command);
    if basename.is_empty() || basename.contains('.') {
        return Availability::Missing;
    }
    // An extensionless command can resolve through a PATHEXT suffix this
    // process does not know, so a missing literal file proves nothing.
    Availability::Unknown
}
