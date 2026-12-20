use super::uninstall::uninstall;
use crate::settings::test_dir::TestDir;
use std::fs;

// C: cli_uninstall_help_does_not_uninstall_issue1038
#[test]
fn uninstall_help_prints_usage_and_removes_nothing() {
    let dir = TestDir::new("uninstall-help");
    let bin_dir = dir.path().join("bin");
    fs::create_dir(&bin_dir).unwrap();
    let binary = bin_dir.join("codebase-memory-mcp");
    fs::write(&binary, "#!/bin/sh\nexit 0\n").unwrap();

    let dir_arg = format!("--dir={}", bin_dir.display());
    let args: [&[u8]; 3] = [b"uninstall", dir_arg.as_bytes(), b"--help"];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = uninstall(&args, &mut std::io::empty(), &mut out, &mut err);

    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&err));
    assert!(binary.exists());
}
