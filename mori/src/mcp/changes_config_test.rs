use super::*;

unsafe extern "C" {
    fn cbm_test_config_load(path: Text, optional: bool) -> Handle;
    fn cbm_test_config_free(config: Handle);
    fn cbm_test_config_digest(config: *const c_void) -> Text;
    fn cbm_test_config_is_test_file(config: *const c_void, file: Text) -> bool;
    fn cbm_mem_class_live_bytes(class: i32) -> usize;
}
struct Config(Handle);
impl Drop for Config {
    fn drop(&mut self) {
        // SAFETY: the loader transferred ownership of one configuration.
        unsafe { cbm_test_config_free(self.0) };
    }
}
impl Config {
    fn load(file: &Path, optional: bool) -> Option<Self> {
        // SAFETY: the path lives through loading. Null indicates rejection.
        let raw = unsafe { cbm_test_config_load(path(file).as_ptr(), optional) };
        (!raw.is_null()).then(|| Self(raw))
    }
    fn digest(&self) -> CString {
        // SAFETY: the configuration owns its terminated digest.
        unsafe { CStr::from_ptr(cbm_test_config_digest(self.0)).to_owned() }
    }
    fn matches(&self, file: &str) -> bool {
        // SAFETY: the live configuration borrows the path for this call.
        unsafe { cbm_test_config_is_test_file(self.0, c(file).as_ptr()) }
    }
}
fn config_test(run: impl FnOnce(&Path)) {
    isolated(|dir| {
        // SAFETY: CBM_MEM_CLASS_ARENA in foundation/mem_core.h.
        let bytes = || unsafe { cbm_mem_class_live_bytes(6) };
        let before = bytes();
        run(&dir.join("project.json"));
        assert_eq!(bytes(), before);
    });
}

#[test]
fn optional_config() {
    config_test(|file| {
        let missing = Config::load(file, true).unwrap();
        let absent = missing.digest();
        assert_eq!(absent.as_bytes().len(), 64);
        assert!(!missing.matches("tests/example.c"));
        drop(missing);
        assert!(Config::load(file, false).is_none());
        fs::write(file,r#"{"test_impact":{"version":1,"tests":{"test_globs":["spec/**","**/*_test.c"]}}}"#).unwrap();
        let config = Config::load(file, false).unwrap();
        for name in ["spec/nested/test.c", "src/parser_test.c", "parser_test.c"]
        {
            assert!(config.matches(name));
        }
        for name in ["src/parser.c", "other/spec/parser.c"] {
            assert!(!config.matches(name));
        }
        let digest = config.digest();
        assert_ne!(absent, digest);
        drop(config);
        assert_eq!(Config::load(file, false).unwrap().digest(), digest);
        for empty in [
            "{}",
            r#"{"extra_extensions":{".foo":"c"}}"#,
            r#"{"test_impact":{"version":1}}"#,
            r#"{"test_impact":{"version":1,"tests":{"test_globs":[]}}}"#,
        ] {
            fs::write(file, empty).unwrap();
            assert!(
                !Config::load(file, false).unwrap().matches("spec/example.c")
            );
        }
        for n in [65536, 65537] {
            fs::write(file, format!("{{}}{}", " ".repeat(n - 2))).unwrap();
            assert_eq!(Config::load(file, false).is_some(), n == 65536);
        }
    });
}

#[test]
fn malformed_config() {
    config_test(|file| {
        for text in [
            "",
            "[]",
            "{",
            "{\"test_impact\":null}",
            "{\"test_impact\":{}}",
            "{\"test_impact\":{\"version\":2}}",
            "{\"test_impact\":{\"version\":1.0}}",
            "{\"test_impact\":{\"version\":1,\"version\":1}}",
            "{\"test_impact\":{\"version\":1,\"tests\":[]}}",
            "{\"test_impact\":{\"version\":1,\"tests\":{\"test_globs\":\"test*\"}}}",
            "{\"test_impact\":{\"version\":1,\"tests\":{\"test_globs\":[3]}}}",
            "{\"test_impact\":{\"version\":1,\"tests\":{\"test_globs\":[\"\"]}}}",
            "{\"test_impact\":{\"version\":1,\"tests\":{\"test_globs\":[\"!spec/**\"]}}}",
            "{\"test_impact\":{\"version\":1,\"tests\":{\"test_globs\":[\"#spec/**\"]}}}",
            "{\"test_impact\":{\"version\":1,\"tests\":{\"test_globs\":[\"spec/**\\nother/**\"]}}}",
            "{\"test_impact\":{\"version\":1,\"tests\":{\"test_globs\":[\"spec/**\\u0000other/**\"]}}}",
            "{\"test_impact\":{\"version\":1,\"tests\":{\"test_globs\":[],\"test_globs\":[]}}}",
        ] {
            fs::write(file, text).unwrap();
            assert!(Config::load(file, true).is_none(), "{text}");
        }
        assert!(Config::load(file.parent().unwrap(), true).is_none());
    });
}

#[test]
fn directory_globs() {
    config_test(|file| {
        fs::write(file,r#"{"test_impact":{"version":1,"tests":{"test_globs":["tests/","/spec/","fixtures"]}}}"#).unwrap();
        let config = Config::load(file, false).unwrap();
        for name in [
            "tests/case.c",
            "nested/tests/case.c",
            "spec/case.c",
            "fixtures/data.c",
        ] {
            assert!(config.matches(name));
        }
        for name in ["nested/spec/case.c", "tests", "src/testing.c"] {
            assert!(!config.matches(name));
        }
    });
}
