use super::*;
use std::ffi::CString;

unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

const INFO: c_int = 1;
const WARN: c_int = 2;

/// The sink and the log level are process state shared by these tests.
static SINK_TESTS: Mutex<()> = Mutex::new(());

/// Everything written to `out`, which this closes.
fn rendered(out: *mut FILE) -> String {
    let mut text = vec![0u8; 16384];
    // SAFETY: `out` is the live stream from tmpfile and `text` holds the
    // bytes fread may write.
    let size = unsafe {
        assert_eq!(libc::fseek(out, 0, libc::SEEK_SET), 0);
        let size = libc::fread(text.as_mut_ptr().cast(), 1, text.len(), out);
        libc::fclose(out);
        size
    };
    text.truncate(size);
    String::from_utf8(text).unwrap()
}

// C: cli_progress_sink_enables_lifecycle_info_then_restores_quiet_default
#[test]
fn progress_sink_enables_lifecycle_info_then_restores_quiet_default() {
    let _serial = SINK_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: tmpfile takes no arguments; the logger calls take a level and
    // NUL-terminated strings, with NULL ending the key and value list.
    let (out, quiet, restored) = unsafe {
        let saved = cbm_log_get_level();
        let out = libc::tmpfile();
        assert!(!out.is_null());
        cbm_log_set_level(WARN);

        cbm_progress_sink_init(out);
        let quiet = cbm_log_get_level();
        cbm_log(
            INFO,
            c"pipeline.discover".as_ptr(),
            c"files".as_ptr(),
            c"3".as_ptr(),
            std::ptr::null::<c_char>(),
        );
        cbm_progress_sink_fini();
        let restored = cbm_log_get_level();
        cbm_log_set_level(saved);
        (out, quiet, restored)
    };
    let rendered = rendered(out);
    assert_eq!(quiet, INFO);
    assert_eq!(restored, WARN);
    assert!(
        rendered.contains("Discovering files (3 found)"),
        "{rendered}"
    );
}

// C: cli_progress_sink_serializes_concurrent_callbacks
#[test]
fn progress_sink_serializes_concurrent_callbacks() {
    const THREADS: i32 = 4;
    const ROUNDS: usize = 32;
    let _serial = SINK_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: tmpfile takes no arguments.
    let out = unsafe { libc::tmpfile() };
    assert!(!out.is_null());
    cbm_progress_sink_init(out);

    let start = std::sync::Barrier::new(THREADS as usize);
    std::thread::scope(|scope| {
        for worker in 0..THREADS {
            let start = &start;
            scope.spawn(move || {
                let counts = CString::new(format!(
                    "level=info msg=gbuf.dump nodes={} edges={}",
                    1000 + worker,
                    2000 + worker
                ))
                .unwrap();
                let progress = CString::new(format!(
                    "level=info msg=parallel.extract.progress done={} \
                     total={THREADS}",
                    worker + 1
                ))
                .unwrap();
                start.wait();
                for _ in 0..ROUNDS {
                    // SAFETY: both lines are live NUL-terminated strings.
                    unsafe {
                        cbm_progress_sink_fn(counts.as_ptr());
                        cbm_progress_sink_fn(progress.as_ptr());
                    }
                }
            });
        }
    });

    // SAFETY: the line is a NUL-terminated literal.
    unsafe {
        cbm_progress_sink_fn(
            c"level=info msg=pipeline.done elapsed_ms=1".as_ptr(),
        );
    }
    cbm_progress_sink_fini();
    let rendered = rendered(out);
    assert!(rendered.contains("Done: "), "{rendered}");
}
