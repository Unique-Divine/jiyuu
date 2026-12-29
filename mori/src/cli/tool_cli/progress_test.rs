use super::*;

#[test]
fn cli_progress_visibility_policy() {
    assert!(enabled(true, false, false));
    assert!(enabled(false, false, true));
    assert!(!enabled(false, false, false));
    assert!(!enabled(false, true, true));
    assert!(!enabled(true, true, true));
}

#[test]
fn cli_progress_sink_accepts_worker_json_logs() {
    let mut out = Vec::new();
    let mut sink = Progress::new(false);
    sink.render(
        br#"{"level":"info","event":"pipeline.discover","files":"3"}"#,
        &mut out,
    );
    sink.render(
        br#"{"level":"info","event":"pass.start","pass":"structure"}"#,
        &mut out,
    );
    sink.finish(&mut out);
    assert_eq!(
        out,
        b"  Discovering files (3 found)\n[1/9] Building file structure\n"
    );
}

#[test]
fn cli_progress_sink_suppresses_noise_and_preserves_failures() {
    let mut out = Vec::new();
    let mut sink = Progress::new(false);
    for line in [
        b"level=info msg=parallel.extract.progress done=1 total=2".as_slice(),
        b"level=debug msg=worker.detail value=drop-debug",
        br#"{"level":"info","event":"worker.detail","value":"drop-info"}"#,
        b"level=warn msg=worker.warning detail=keep-text",
        br#"{"level":"error","event":"worker.failure","detail":"keep-json"}"#,
    ] {
        sink.render(line, &mut out);
    }
    sink.finish(&mut out);
    assert_eq!(out, b"\r  Extracting: 1/2 files (50%)\nlevel=warn msg=worker.warning detail=keep-text\n{\"level\":\"error\",\"event\":\"worker.failure\",\"detail\":\"keep-json\"}\n");
}

#[test]
fn cli_progress_sink_preserves_explicit_verbose_diagnostics() {
    let mut sink = Progress::new(true);
    let mut out = Vec::new();
    sink.render(
        b"level=info msg=cli.daemon.spawned hint=keep-info",
        &mut out,
    );
    sink.render(b"level=debug msg=cli.detail value=keep-debug", &mut out);
    assert_eq!(out, b"level=info msg=cli.daemon.spawned hint=keep-info\nlevel=debug msg=cli.detail value=keep-debug\n");
}

#[test]
fn safe_tool_name() {
    assert_eq!(tool_name(b"index_repository"), "index_repository");
    assert_eq!(tool_name(b"bad name"), "tool");
    assert_eq!(tool_name(b""), "tool");
}

#[test]
fn index_supervisor_drains_terminal_backlog_into_request_progress_callback() {
    let mut sink = Progress::new(false);
    let mut out = Vec::new();
    sink.render(b"async worker clean probe", &mut out);
    sink.render(b"level=info msg=pipeline.discover files=7", &mut out);
    sink.render(
        br#"{"level":"info","event":"pass.start","pass":"structure"}"#,
        &mut out,
    );
    for i in 0..1024 {
        sink.render(format!("terminal-backlog-{i:04}").as_bytes(), &mut out);
    }
    sink.render(b"terminal-backlog-sentinel", &mut out);
    sink.finish(&mut out);
    assert_eq!(
        out,
        b"  Discovering files (7 found)\n[1/9] Building file structure\n"
    );
}
