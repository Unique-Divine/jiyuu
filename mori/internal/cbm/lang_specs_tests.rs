//! Regression tests for the language-spec tables.
//!
//! `lang_specs.golden` is the dump of every row as the C tables served it
//! when the Rust tables replaced them (the parity suite showed the two equal
//! on every field). A deliberate table change updates the golden file: run
//! the tests with `MORI_BLESS_LANG_SPECS=1` and review the diff.

use std::ffi::{CStr, c_char, c_int};
use std::fmt::Write as _;

use super::*;

unsafe extern "C" {
    fn ts_language_symbol_count(language: *const RawLanguage) -> u32;
}

// Factories from the C table before its removal in PR 513.
// https://github.com/Unique-Divine/jiyuu/pull/513
const BASELINE_FACTORIES: &[(c_int, TsFactory)] = &[
    (lang::GO, tree_sitter_go),
    (lang::PYTHON, tree_sitter_python),
    (lang::JAVASCRIPT, tree_sitter_javascript),
    (lang::TYPESCRIPT, tree_sitter_typescript),
    (lang::TSX, tree_sitter_tsx),
    (lang::RUST, tree_sitter_rust),
    (lang::JAVA, tree_sitter_java),
    (lang::CPP, tree_sitter_cpp),
    (lang::CSHARP, tree_sitter_c_sharp),
    (lang::PHP, tree_sitter_php_only),
    (lang::LUA, tree_sitter_lua),
    (lang::SCALA, tree_sitter_scala),
    (lang::KOTLIN, tree_sitter_kotlin),
    (lang::RUBY, tree_sitter_ruby),
    (lang::C, tree_sitter_c),
    (lang::BASH, tree_sitter_bash),
    (lang::ZIG, tree_sitter_zig),
    (lang::ELIXIR, tree_sitter_elixir),
    (lang::HASKELL, tree_sitter_haskell),
    (lang::OCAML, tree_sitter_ocaml),
    (lang::OBJC, tree_sitter_objc),
    (lang::SWIFT, tree_sitter_swift),
    (lang::DART, tree_sitter_dart),
    (lang::PERL, tree_sitter_perl),
    (lang::GROOVY, tree_sitter_groovy),
    (lang::ERLANG, tree_sitter_erlang),
    (lang::R, tree_sitter_r),
    (lang::HTML, tree_sitter_html),
    (lang::CSS, tree_sitter_css),
    (lang::SCSS, tree_sitter_scss),
    (lang::YAML, tree_sitter_yaml),
    (lang::TOML, tree_sitter_toml),
    (lang::HCL, tree_sitter_hcl),
    (lang::SQL, tree_sitter_sql),
    (lang::DOCKERFILE, tree_sitter_dockerfile),
    (lang::CLOJURE, tree_sitter_clojure),
    (lang::FSHARP, tree_sitter_fsharp),
    (lang::JULIA, tree_sitter_julia),
    (lang::VIMSCRIPT, tree_sitter_vim),
    (lang::NIX, tree_sitter_nix),
    (lang::COMMONLISP, tree_sitter_commonlisp),
    (lang::ELM, tree_sitter_elm),
    (lang::FORTRAN, tree_sitter_fortran),
    (lang::CUDA, tree_sitter_cuda),
    (lang::COBOL, tree_sitter_COBOL),
    (lang::VERILOG, tree_sitter_verilog),
    (lang::EMACSLISP, tree_sitter_elisp),
    (lang::JSON, tree_sitter_json),
    (lang::XML, tree_sitter_xml),
    (lang::MARKDOWN, tree_sitter_markdown),
    (lang::MAKEFILE, tree_sitter_make),
    (lang::CMAKE, tree_sitter_cmake),
    (lang::PROTOBUF, tree_sitter_proto),
    (lang::GRAPHQL, tree_sitter_graphql),
    (lang::VUE, tree_sitter_vue),
    (lang::SVELTE, tree_sitter_svelte),
    (lang::MESON, tree_sitter_meson),
    (lang::GLSL, tree_sitter_glsl),
    (lang::INI, tree_sitter_ini),
    (lang::MATLAB, tree_sitter_matlab),
    (lang::LEAN, tree_sitter_lean),
    (lang::FORM, tree_sitter_form),
    (lang::MAGMA, tree_sitter_magma),
    (lang::WOLFRAM, tree_sitter_wolfram),
    (lang::SOLIDITY, tree_sitter_solidity),
    (lang::TYPST, tree_sitter_typst),
    (lang::GDSCRIPT, tree_sitter_gdscript),
    (lang::QML, tree_sitter_qmljs),
    (lang::CFSCRIPT, tree_sitter_cfscript),
    (lang::CFML, tree_sitter_cfml),
    (lang::GLEAM, tree_sitter_gleam),
    (lang::POWERSHELL, tree_sitter_powershell),
    (lang::PASCAL, tree_sitter_pascal),
    (lang::DLANG, tree_sitter_d),
    (lang::SCHEME, tree_sitter_scheme),
    (lang::CHIALISP, tree_sitter_chialisp),
    (lang::FENNEL, tree_sitter_fennel),
    (lang::FISH, tree_sitter_fish),
    (lang::AWK, tree_sitter_awk),
    (lang::ZSH, tree_sitter_zsh),
    (lang::TCL, tree_sitter_tcl),
    (lang::ADA, tree_sitter_ada),
    (lang::AGDA, tree_sitter_agda),
    (lang::RACKET, tree_sitter_racket),
    (lang::ODIN, tree_sitter_odin),
    (lang::RESCRIPT, tree_sitter_rescript),
    (lang::PURESCRIPT, tree_sitter_purescript),
    (lang::NICKEL, tree_sitter_nickel),
    (lang::CRYSTAL, tree_sitter_crystal),
    (lang::TEAL, tree_sitter_teal),
    (lang::HARE, tree_sitter_hare),
    (lang::PONY, tree_sitter_pony),
    (lang::LUAU, tree_sitter_luau),
    (lang::JANET, tree_sitter_janet_simple),
    (lang::SWAY, tree_sitter_sway),
    (lang::NASM, tree_sitter_nasm),
    (lang::ASSEMBLY, tree_sitter_asm),
    (lang::ASTRO, tree_sitter_astro),
    (lang::BLADE, tree_sitter_blade),
    (lang::JUST, tree_sitter_just),
    (lang::GOTEMPLATE, tree_sitter_gotmpl),
    (lang::TEMPL, tree_sitter_templ),
    (lang::LIQUID, tree_sitter_liquid),
    (lang::JINJA2, tree_sitter_jinja2),
    (lang::PRISMA, tree_sitter_prisma),
    (lang::HYPRLANG, tree_sitter_hyprlang),
    (lang::DOTENV, tree_sitter_dotenv),
    (lang::DIFF, tree_sitter_diff),
    (lang::WGSL, tree_sitter_wgsl),
    (lang::KDL, tree_sitter_kdl),
    (lang::JSON5, tree_sitter_json5),
    (lang::JSONNET, tree_sitter_jsonnet),
    (lang::RON, tree_sitter_ron),
    (lang::THRIFT, tree_sitter_thrift),
    (lang::CAPNP, tree_sitter_capnp),
    (lang::PROPERTIES, tree_sitter_properties),
    (lang::SSHCONFIG, tree_sitter_ssh_config),
    (lang::BIBTEX, tree_sitter_bibtex),
    (lang::STARLARK, tree_sitter_starlark),
    (lang::BICEP, tree_sitter_bicep),
    (lang::CSV, tree_sitter_csv),
    (lang::REQUIREMENTS, tree_sitter_requirements),
    (lang::HLSL, tree_sitter_hlsl),
    (lang::VHDL, tree_sitter_vhdl),
    (lang::SYSTEMVERILOG, tree_sitter_systemverilog),
    (lang::DEVICETREE, tree_sitter_devicetree),
    (lang::LINKERSCRIPT, tree_sitter_linkerscript),
    (lang::GN, tree_sitter_gn),
    (lang::KCONFIG, tree_sitter_kconfig),
    (lang::BITBAKE, tree_sitter_bitbake),
    (lang::SMALI, tree_sitter_smali),
    (lang::TABLEGEN, tree_sitter_tablegen),
    (lang::ISPC, tree_sitter_ispc),
    (lang::CAIRO, tree_sitter_cairo),
    (lang::MOVE, tree_sitter_move),
    (lang::SQUIRREL, tree_sitter_squirrel),
    (lang::FUNC, tree_sitter_func),
    (lang::REGEX, tree_sitter_regex),
    (lang::JSDOC, tree_sitter_jsdoc),
    (lang::RST, tree_sitter_rst),
    (lang::BEANCOUNT, tree_sitter_beancount),
    (lang::MERMAID, tree_sitter_mermaid),
    (lang::PUPPET, tree_sitter_puppet),
    (lang::PO, tree_sitter_po),
    (lang::GITATTRIBUTES, tree_sitter_gitattributes),
    (lang::GITIGNORE, tree_sitter_gitignore),
    (lang::SLANG, tree_sitter_slang),
    (lang::LLVM_IR, tree_sitter_llvm),
    (lang::SMITHY, tree_sitter_smithy),
    (lang::WIT, tree_sitter_wit),
    (lang::TLAPLUS, tree_sitter_tlaplus),
    (lang::PKL, tree_sitter_pkl),
    (lang::GOMOD, tree_sitter_gomod),
    (lang::APEX, tree_sitter_apex),
    (lang::SOQL, tree_sitter_soql),
    (lang::SOSL, tree_sitter_sosl),
    (lang::KUSTOMIZE, tree_sitter_yaml),
    (lang::K8S, tree_sitter_yaml),
    (lang::PINE, tree_sitter_pine),
    (lang::MOJO, tree_sitter_mojo),
    (lang::OBJECTSCRIPT_UDL, tree_sitter_objectscript_udl),
    (lang::OBJECTSCRIPT_ROUTINE, tree_sitter_objectscript_routine),
    (lang::OPENAPI, tree_sitter_json),
    (lang::ARKTS, tree_sitter_arkts),
    (lang::PLSQL, tree_sitter_plsql),
];

#[test]
fn every_accessor_returns_the_baseline_grammar() {
    let mut expected = [ptr::null(); lang::COUNT as usize];
    for &(language, factory) in BASELINE_FACTORIES {
        // SAFETY: Each factory takes no input and returns static data.
        expected[language as usize] = unsafe { factory() };
    }
    for (language, expected) in expected.into_iter().enumerate() {
        assert_eq!(
            cbm_ts_language(language as c_int),
            expected,
            "language {language}"
        );
    }
}

fn kinds_text(list: *const *const c_char) -> String {
    if list.is_null() {
        return "NULL".to_owned();
    }
    let mut out = String::from("[");
    let mut i = 0;
    loop {
        // SAFETY: Every kind list in the tables ends in a null pointer.
        let name = unsafe { *list.add(i) };
        if name.is_null() {
            break;
        }
        if i > 0 {
            out.push(' ');
        }
        // SAFETY: Kind names are static C strings.
        out.push_str(&unsafe { CStr::from_ptr(name) }.to_string_lossy());
        i += 1;
    }
    out.push(']');
    out
}

fn str_text(s: *const c_char) -> String {
    if s.is_null() {
        "NULL".to_owned()
    } else {
        // SAFETY: Non-null strings in the tables are static C strings.
        format!("{:?}", unsafe { CStr::from_ptr(s) })
    }
}

fn embedded_text(list: *const CbmEmbeddedLangSpec) -> String {
    if list.is_null() {
        return "NULL".to_owned();
    }
    let mut out = String::new();
    let mut i = 0;
    loop {
        // SAFETY: Every embedded list ends in an entry with a null script.
        let entry = unsafe { &*list.add(i) };
        if entry.script_node_type.is_null() {
            break;
        }
        if i > 0 {
            out.push(' ');
        }
        let _ = write!(
            out,
            "{} {} -> {};",
            str_text(entry.script_node_type),
            str_text(entry.content_node_type),
            entry.embedded_language
        );
        i += 1;
    }
    out
}

/// The dump of every accessor for one language value.
fn dump_lang(out: &mut String, lang: c_int) {
    let spec = cbm_lang_spec(lang);
    let grammar = cbm_ts_language(lang);
    let symbols = if grammar.is_null() {
        "none".to_owned()
    } else {
        // SAFETY: A non-null grammar is a static TSLanguage.
        unsafe { ts_language_symbol_count(grammar) }.to_string()
    };
    let _ = writeln!(
        out,
        "lang {lang}: grammar_symbols={symbols} conditional_block_types={}",
        kinds_text(cbm_conditional_block_types(lang))
    );
    if spec.is_null() {
        let _ = writeln!(out, "  spec NULL");
        return;
    }
    // SAFETY: A non-null spec points into the static table.
    let spec = unsafe { &*spec };
    let fields = [
        ("function_node_types", spec.function_node_types),
        ("class_node_types", spec.class_node_types),
        ("field_node_types", spec.field_node_types),
        ("module_node_types", spec.module_node_types),
        ("call_node_types", spec.call_node_types),
        ("import_node_types", spec.import_node_types),
        ("import_from_types", spec.import_from_types),
        ("branching_node_types", spec.branching_node_types),
        ("variable_node_types", spec.variable_node_types),
        ("assignment_node_types", spec.assignment_node_types),
        ("throw_node_types", spec.throw_node_types),
        ("decorator_node_types", spec.decorator_node_types),
        ("env_access_functions", spec.env_access_functions),
        (
            "env_access_member_patterns",
            spec.env_access_member_patterns,
        ),
    ];
    let _ = writeln!(out, "  language {}", spec.language);
    for (name, list) in fields {
        let _ = writeln!(out, "  {name} {}", kinds_text(list));
    }
    let _ = writeln!(
        out,
        "  throws_clause_field {}",
        str_text(spec.throws_clause_field)
    );
    let _ = writeln!(out, "  ts_factory {}", spec.ts_factory.is_some());
    let _ = writeln!(
        out,
        "  embedded_imports {}",
        embedded_text(spec.embedded_imports)
    );
}

fn dump() -> String {
    let mut out = String::new();
    for lang in [-1000, -2, -1].into_iter().chain(0..lang::COUNT).chain([
        lang::COUNT,
        lang::COUNT + 1,
        100_000,
    ]) {
        dump_lang(&mut out, lang);
    }
    out
}

#[test]
fn every_accessor_matches_the_golden_dump() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../internal/cbm/lang_specs.golden"
    );
    let actual = dump();
    if std::env::var_os("MORI_BLESS_LANG_SPECS").is_some() {
        std::fs::write(path, &actual).unwrap();
    }
    let expected = std::fs::read_to_string(path).unwrap();
    if actual != expected {
        let first = actual.lines().zip(expected.lines()).find(|(a, e)| a != e);
        panic!(
            "lang_specs tables differ from {path}; first differing line: \
             {first:?}. Rerun with MORI_BLESS_LANG_SPECS=1 for a deliberate \
             change and review the diff."
        );
    }
}

#[test]
fn rows_carry_their_own_language() {
    let mut rows = 0;
    for lang in 0..lang::COUNT {
        let spec = cbm_lang_spec(lang);
        if !spec.is_null() {
            // SAFETY: A non-null spec points into the static table.
            assert_eq!(unsafe { (*spec).language }, lang);
            rows += 1;
        }
    }
    assert!(rows > 150, "{rows} rows");
}
