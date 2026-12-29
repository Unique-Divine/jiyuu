use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Make variables read from the environment that change the C objects.
const MAKE_ENV_VARS: &[&str] = &["CC", "CXX", "CFLAGS_EXTRA", "TEST_SEAMS"];

/// Make variables pinned on the command line, which overrides the
/// environment: each one also needs link flags the archive cannot carry.
const PINNED_MAKE_VARS: &[&str] = &[
    "MEMWASTE=0",
    "MEMWASTE_ACCESS=0",
    "MEMWASTE_PROFILE=0",
    "TEST_COVERAGE=0",
];

pub fn build() {
    println!("cargo:rerun-if-env-changed=MORI_C_BUILD_DIR");
    println!("cargo:rerun-if-env-changed=MORI_MAKE_JOBS");
    println!("cargo:rerun-if-env-changed=MORI_WITH_UI");
    println!("cargo:rerun-if-env-changed=MORI_REUSE_UI");
    if let Err(message) = build_and_link() {
        panic!("mori-native-sys build.rs: {message}");
    }
}

fn build_and_link() -> Result<(), String> {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").map_err(|e| e.to_string())?,
    );
    let mori_dir = manifest_dir
        .parent()
        .ok_or("crate has no parent directory")?
        .to_path_buf();
    let build_dir_arg = env::var("MORI_C_BUILD_DIR")
        .unwrap_or_else(|_| "build/mori-rs".to_string());
    let build_dir = mori_dir.join(&build_dir_arg);
    let jobs = env::var("MORI_MAKE_JOBS").unwrap_or_else(|_| "4".into());
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    for path in ["src", "internal", "vendored", "Makefile.cbm"] {
        println!("cargo:rerun-if-changed={}", mori_dir.join(path).display());
    }
    for path in ["grammars.lock.json", ".grammars.stamp"] {
        println!("cargo:rerun-if-changed={}", mori_dir.join(path).display());
    }
    for var in MAKE_ENV_VARS {
        println!("cargo:rerun-if-env-changed={var}");
    }

    check_grammars(&mori_dir)?;

    let with_ui = env::var("MORI_WITH_UI").as_deref() == Ok("1");
    if with_ui {
        for path in [
            "graph-ui/src",
            "graph-ui/index.html",
            "graph-ui/package.json",
            "graph-ui/bun.lock",
            "graph-ui/tools/license-build-inventory.ts",
            "graph-ui/stubs",
            "graph-ui/vendor",
            "scripts/graph-ui.ts",
            "scripts/ui_browser_licenses.py",
            "graph-ui/vite.config.ts",
            "graph-ui/tsconfig.json",
            "graph-ui/tsconfig.node.json",
        ] {
            let path = mori_dir.join(path);
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    run_make(&mori_dir, &build_dir_arg, &jobs, &target_os, with_ui)?;

    // Test and ordinary builds can share a build directory. Keep their
    // archives distinct even when Cargo reuses the other profile's output.
    #[cfg(feature = "linked-test-hooks")]
    let build_dir = build_dir.join("linked-tests");
    let archive = build_dir.join("libmori-c.a");
    if !archive.is_file() {
        return Err(format!("make did not produce {}", archive.display()));
    }
    // A deleted or rebuilt archive (for example after `make clean-c`)
    // re-runs this script.
    println!("cargo:rerun-if-changed={}", archive.display());
    println!("cargo::metadata=build_dir={}", build_dir.display());
    Ok(())
}

const GRAMMARS_HINT: &str = "run `just --justfile mori/justfile grammars` \
 (or `just mori-build`) to install them";

/// Checks the installed grammars against their stamp without hashing: the
/// stamp names the archive in `grammars.lock.json`, and every stamped file
/// has the size and mtime recorded at install (the same quick check
/// `scripts/grammars-fetch.ts` runs before it re-verifies anything).
fn check_grammars(mori_dir: &Path) -> Result<(), String> {
    let read_json = |name: &str| -> Result<serde_json::Value, String> {
        let path = mori_dir.join(name);
        let text = std::fs::read_to_string(&path).map_err(|e| {
            format!(
                "grammars missing ({}: {e}); {GRAMMARS_HINT}",
                path.display()
            )
        })?;
        serde_json::from_str(&text).map_err(|e| {
            format!("grammars stale ({}: {e}); {GRAMMARS_HINT}", path.display())
        })
    };
    let lock = read_json("grammars.lock.json")?;
    let stamp = read_json(".grammars.stamp")?;
    let stale = |why: String| format!("grammars stale ({why}); {GRAMMARS_HINT}");
    let want = lock["sha256"]
        .as_str()
        .ok_or_else(|| stale("grammars.lock.json has no sha256".into()))?;
    if stamp["archiveSha256"].as_str() != Some(want) {
        return Err(stale("installed from a different archive".into()));
    }
    let tree = mori_dir.join(
        lock["path"]
            .as_str()
            .unwrap_or("internal/cbm/vendored/grammars"),
    );
    let files = stamp["files"]
        .as_object()
        .filter(|files| !files.is_empty())
        .ok_or_else(|| stale("stamp lists no files".into()))?;
    for (rel, stat) in files {
        let recorded = (stat[0].as_u64(), stat[1].as_f64());
        let (Some(size), Some(mtime_ms)) = recorded else {
            return Err(stale(format!("bad stamp entry for {rel}")));
        };
        let meta = std::fs::symlink_metadata(tree.join(rel))
            .map_err(|_| stale(format!("missing: {rel}")))?;
        let seen_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64() * 1000.0);
        let same_mtime = seen_ms.is_some_and(|ms| (ms - mtime_ms).abs() < 1.0);
        if !meta.is_file() || meta.len() != size || !same_mtime {
            return Err(stale(format!("changed since install: {rel}")));
        }
    }
    Ok(())
}

/// Default compilers, as `mori/scripts/env.sh` picks them.
fn default_compilers(target_os: &str) -> (&'static str, &'static str) {
    if target_os == "macos" {
        ("cc", "c++")
    } else {
        ("gcc", "g++")
    }
}

fn run_make(
    mori_dir: &Path,
    build_dir_arg: &str,
    jobs: &str,
    target_os: &str,
    with_ui: bool,
) -> Result<(), String> {
    let (default_cc, default_cxx) = default_compilers(target_os);
    let cc = env::var("CC").unwrap_or_else(|_| default_cc.into());
    let cxx = env::var("CXX").unwrap_or_else(|_| default_cxx.into());
    let mut cmd = Command::new("make");
    cmd.current_dir(mori_dir)
        .args(["-f", "Makefile.cbm"])
        .arg(format!("-j{jobs}"))
        .arg("libmori-c")
        .arg(format!(
            "LINKED_TEST_HOOKS={}",
            u8::from(cfg!(feature = "linked-test-hooks"))
        ))
        .arg(format!("BUILD_DIR={build_dir_arg}"))
        .arg(format!("CC={cc}"))
        .arg(format!("CXX={cxx}"))
        .args(PINNED_MAKE_VARS)
        .arg(format!("LIBMORI_WITH_UI={}", u8::from(with_ui)))
        // Cargo's jobserver and an outer make must not change -j.
        .env_remove("MAKEFLAGS")
        .env_remove("MFLAGS")
        .env_remove("MAKELEVEL");
    // Cargo locks each profile separately, so `cargo build` and
    // `cargo build --release` (or clippy beside test) can reach this point
    // together. They share BUILD_DIR; one make at a time keeps them from
    // racing on the same objects and archive.
    let build_dir = mori_dir.join(build_dir_arg);
    std::fs::create_dir_all(&build_dir)
        .map_err(|e| format!("could not create {}: {e}", build_dir.display()))?;
    let lock_path = build_dir.join(".libmori-c.lock");
    let lock = std::fs::File::create(&lock_path)
        .map_err(|e| format!("could not open {}: {e}", lock_path.display()))?;
    lock.lock()
        .map_err(|e| format!("could not lock {}: {e}", lock_path.display()))?;
    if with_ui {
        // Make links the embedded assets but no longer builds them.
        let status = Command::new("bun")
            .current_dir(mori_dir)
            .args(["scripts/graph-ui.ts", "embed", build_dir_arg])
            .env("CC", &cc)
            // Cargo owns stdout; show the UI build with make's output.
            .stdout(std::io::stderr())
            .status()
            .map_err(|e| format!("could not run bun in mori/: {e}"))?;
        if !status.success() {
            return Err(format!(
                "`bun scripts/graph-ui.ts embed {build_dir_arg}` failed ({status}); see the output above"
            ));
        }
    }
    let output = cmd
        .output()
        .map_err(|e| format!("could not run make in mori/: {e}"))?;
    drop(lock);
    // Stdout of a build script is cargo's channel; keep make's output on
    // stderr (shown with `cargo build -vv` or on failure).
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        return Err(format!(
            "`make -f Makefile.cbm libmori-c` failed ({}); see the output above",
            output.status
        ));
    }
    Ok(())
}
