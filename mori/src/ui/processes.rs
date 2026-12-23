//! `/api/processes`: this process and every running `mori`.

use crate::ui_logs::push_escaped;

/// The fields of the process that answers.
struct Own {
    rss_mb: f64,
    user_s: f64,
    system_s: f64,
    memory_available: bool,
}

/// `kinds` is the part of the JSON that names this platform's units.
fn reply(own: &Own, kinds: &str, rows: &[Vec<u8>]) -> Vec<u8> {
    let mut out = format!(
        "{{\"self_pid\":{},\"self_rss_mb\":{:.1},\"self_user_cpu_s\":{:.1},\
         \"self_sys_cpu_s\":{:.1},{kinds},\"self_memory_available\":{},\
         \"processes\":[",
        std::process::id(),
        own.rss_mb,
        own.user_s,
        own.system_s,
        own.memory_available,
    )
    .into_bytes();
    out.extend(rows.join(&b","[..]));
    out.extend(b"]}");
    out
}

/// One line of `ps -eo pid,pcpu,rss,etime,comm`, when it is a Mori process.
/// The command is a bare name on Linux and a whole path on macOS.
#[cfg_attr(windows, allow(dead_code))]
fn row(line: &str, own_pid: u32) -> Option<Vec<u8>> {
    let mut fields = line.split_ascii_whitespace();
    let pid: u32 = fields.next()?.parse().ok()?;
    let cpu: f32 = fields.next()?.parse().ok()?;
    let rss_kb: u64 = fields.next()?.parse().ok()?;
    let elapsed = fields.next()?;
    let command = fields.collect::<Vec<_>>().join(" ");
    if command.rsplit('/').next() != Some("mori") {
        return None;
    }
    let mut out = format!(
        "{{\"pid\":{pid},\"cpu\":{cpu:.1},\"rss_mb\":{:.1},\
         \"elapsed\":\"{elapsed}\",\"command\":\"",
        rss_kb as f64 / 1024.0,
    )
    .into_bytes();
    push_escaped(&mut out, command.as_bytes());
    out.extend(format!("\",\"is_self\":{}}}", pid == own_pid).bytes());
    Some(out)
}

#[cfg(unix)]
pub(super) fn json() -> Vec<u8> {
    use std::process::{Command, Stdio};

    // SAFETY: getrusage fills the zeroed record, for which zero is valid.
    let (usage, memory_available) = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        let status = libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        (usage, status == 0)
    };
    let seconds =
        |time: libc::timeval| time.tv_sec as f64 + time.tv_usec as f64 / 1e6;
    // The peak is in bytes on macOS and in kilobytes elsewhere.
    let unit = if cfg!(target_os = "macos") { 1024 } else { 1 };
    let own = Own {
        rss_mb: (usage.ru_maxrss / unit) as f64 / 1024.0,
        user_s: seconds(usage.ru_utime),
        system_s: seconds(usage.ru_stime),
        memory_available,
    };
    let listing = Command::new("ps")
        .args(["-eo", "pid,pcpu,rss,etime,comm"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|output| output.stdout)
        .unwrap_or_default();
    let rows: Vec<_> = String::from_utf8_lossy(&listing)
        .lines()
        .filter_map(|line| row(line, std::process::id()))
        .collect();
    reply(
        &own,
        "\"cpu_unit\":\"percent\",\"memory_kind\":\"resident\",\
         \"self_memory_kind\":\"peak_resident\"",
        &rows,
    )
}

#[cfg(windows)]
pub(super) fn json() -> Vec<u8> {
    use std::time::SystemTime;

    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW,
        Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess,
        PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    /// Seconds from the start of 1601, where Windows time starts, to 1970.
    const UNIX_EPOCH_S: f64 = 11_644_473_600.0;

    fn seconds(time: &FILETIME) -> f64 {
        let ticks =
            u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
        ticks as f64 / 1e7
    }

    fn working_set_mb(process: HANDLE) -> Option<f64> {
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: the handle is open, and the record has the given size.
        unsafe {
            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            (K32GetProcessMemoryInfo(process, &mut counters, size) != 0)
                .then(|| counters.WorkingSetSize as f64 / (1024.0 * 1024.0))
        }
    }

    /// Creation, kernel and user time.
    fn times(process: HANDLE) -> Option<[f64; 3]> {
        // SAFETY: the handle is open, and each output is writable.
        unsafe {
            let mut times: [FILETIME; 4] = std::mem::zeroed();
            let [created, exited, kernel, user] = &mut times;
            (GetProcessTimes(process, created, exited, kernel, user) != 0)
                .then(|| [seconds(created), seconds(kernel), seconds(user)])
        }
    }

    fn row(pid: u32) -> Option<Vec<u8>> {
        let access = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
        // SAFETY: a handle that opened is closed below.
        let process = unsafe { OpenProcess(access, 0, pid) };
        if process.is_null() {
            return None;
        }
        let (memory, times) = (working_set_mb(process), times(process));
        // SAFETY: the handle is open and not used again.
        unsafe { CloseHandle(process) };
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0.0, |now| now.as_secs_f64() + UNIX_EPOCH_S);
        // The clock may be a little behind the creation time.
        let elapsed =
            times.map_or(0, |[created, ..]| (now - created).max(0.0) as u64);
        let row = format!(
            "{{\"pid\":{pid},\"cpu\":{:.1},\"rss_mb\":{:.1},\
             \"elapsed\":\"{}-{:02}:{:02}:{:02}\",\"command\":\"mori\",\
             \"is_self\":{},\"cpu_available\":{},\"memory_available\":{}}}",
            times.map_or(0.0, |[_, kernel, user]| kernel + user),
            memory.unwrap_or(0.0),
            elapsed / 86400,
            elapsed % 86400 / 3600,
            elapsed % 3600 / 60,
            elapsed % 60,
            pid == std::process::id(),
            times.is_some(),
            memory.is_some(),
        );
        Some(row.into_bytes())
    }

    let mut rows = Vec::new();
    // SAFETY: the snapshot is closed once, and each entry names its own size.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot != INVALID_HANDLE_VALUE {
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                let name = entry.szExeFile.split(|&unit| unit == 0).next();
                let name = String::from_utf16_lossy(name.unwrap_or_default());
                if name.eq_ignore_ascii_case("mori.exe") {
                    rows.extend(row(entry.th32ProcessID));
                }
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
    }
    // SAFETY: this pseudo handle is always open and needs no close.
    let process = unsafe { GetCurrentProcess() };
    let (memory, times) = (working_set_mb(process), times(process));
    let own = Own {
        rss_mb: memory.unwrap_or(0.0),
        user_s: times.map_or(0.0, |[.., user]| user),
        system_s: times.map_or(0.0, |[_, kernel, _]| kernel),
        memory_available: memory.is_some(),
    };
    reply(
        &own,
        "\"cpu_unit\":\"seconds\",\"memory_kind\":\"working_set\",\
         \"self_memory_kind\":\"working_set\"",
        &rows,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &str) -> Option<String> {
        row(line, 42).map(|row| String::from_utf8(row).unwrap())
    }

    #[test]
    fn rows_are_the_processes_named_mori() {
        for line in [
            "    PID %CPU   RSS     ELAPSED COMMAND",
            "      7  0.0  1024       00:01 mori-dev",
            "      7  0.0  1024       00:01 codebase-memory",
            "      7  0.0  1024       00:01 /opt/mori/bin/other",
            "      7  0.0  1024       00:01",
            "      7  0.0",
            "",
        ] {
            assert_eq!(text(line), None, "{line}");
        }
        assert_eq!(
            text("     42 12.3 52480  1-02:03:04 mori").unwrap(),
            r#"{"pid":42,"cpu":12.3,"rss_mb":51.2,"elapsed":"1-02:03:04","command":"mori","is_self":true}"#
        );
        // macOS prints the path, which may hold characters JSON escapes.
        assert_eq!(
            text(r#"7 0.0 1024 00:01 /Users/a "b"\c/mori"#).unwrap(),
            r#"{"pid":7,"cpu":0.0,"rss_mb":1.0,"elapsed":"00:01","command":"/Users/a \"b\"\\c/mori","is_self":false}"#
        );
    }

    #[test]
    fn a_long_list_stays_whole() {
        let rows: Vec<_> = (0..500)
            .map(|pid| row(&format!("{pid} 0.0 1 00:01 mori"), 1).unwrap())
            .collect();
        let own = Own {
            rss_mb: 0.0,
            user_s: 0.0,
            system_s: 0.0,
            memory_available: true,
        };
        let body = reply(&own, "\"cpu_unit\":\"percent\"", &rows);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["processes"].as_array().unwrap().len(), 500);
    }

    #[cfg(unix)]
    #[test]
    fn decimals_round_as_printf_does() {
        for value in [0.25f64, 0.35, 0.75, 1.25, 2.5, 0.05, 99.95, 0.15] {
            let mut buffer = [0u8; 32];
            // SAFETY: the buffer holds the short text and its terminator.
            let printed = unsafe {
                libc::snprintf(
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    c"%.1f".as_ptr(),
                    value,
                );
                std::ffi::CStr::from_ptr(buffer.as_ptr().cast())
            };
            assert_eq!(format!("{value:.1}"), printed.to_str().unwrap());
        }
    }
}
