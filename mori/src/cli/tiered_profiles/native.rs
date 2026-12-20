use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{self, Write};

use super::{PATH_CAPACITY, sibling_path};
use crate::clients::{
    GraphAccess, GraphDialect, GraphTier, graph_dialect_direct_capable,
    graph_tier_slug, render_graph_profile, render_graph_profile_codex_rc1,
    render_graph_profile_legacy, render_graph_profile_opencode_v0108,
    render_graph_prompt, render_graph_prompt_legacy,
};
use crate::config_text_edit::{self as text, Ownership};
use crate::{ffi_output, stdio::c_transport::FileStream};

// Tier, access, and dialect values from cli/agent_profiles.h.
const TIERS: [c_int; 3] = [0, 1, 2];
const VERIFY: c_int = 1;
const DIRECT: c_int = 0;
const HANDOFF: c_int = 1;

// These types mirror the private installer ABI in cli/cli.c.
#[repr(C)]
struct Profiles {
    label: *const c_char,
    verify_path: *const c_char,
    binary_path: *const c_char,
    legacy_verify_content: *const c_char,
    dialect: c_int,
    force_handoff: bool,
}

#[repr(C)]
#[allow(dead_code)] // The C installer constructs these values.
enum Action {
    Plan,
    PreviewInstall,
    Install,
    PreviewUninstall,
    Uninstall,
}

impl Action {
    fn uninstalling(&self) -> bool {
        matches!(self, Self::PreviewUninstall | Self::Uninstall)
    }
}

#[repr(C)]
struct Services {
    record_plan:
        unsafe extern "C" fn(*const c_char, *const c_char, *const c_char),
    record_error:
        unsafe extern "C" fn(bool, *const c_char, *const c_char, *const c_char),
    prepare_parent: unsafe extern "C" fn(*const c_char) -> bool,
    free_rendered: unsafe extern "C" fn(*mut c_void),
}

// 0 ours, 1 a foreign file left alone, -1 an error.
fn text_status(result: io::Result<Ownership>) -> c_int {
    match result {
        Ok(Ownership::Owned) => 0,
        Ok(Ownership::Foreign) => 1,
        Err(_) => -1,
    }
}

struct Rendered(CString);

impl Rendered {
    fn new(content: Option<String>) -> Option<Self> {
        CString::new(content?).ok().map(Self)
    }

    fn bytes(&self) -> &[u8] {
        self.0.to_bytes()
    }
}

#[derive(Clone, Copy)]
enum Document {
    Agent,
    Prompt,
}

impl Document {
    fn kind(self) -> &'static CStr {
        match self {
            Self::Agent => c"agent",
            Self::Prompt => c"prompt",
        }
    }

    fn operations(self) -> [&'static CStr; 4] {
        match self {
            Self::Agent => [
                c"agent_path",
                c"agent_render",
                c"agent_install",
                c"agent_uninstall",
            ],
            Self::Prompt => [
                c"prompt_path",
                c"prompt_render",
                c"prompt_install",
                c"prompt_uninstall",
            ],
        }
    }

    // SAFETY: The caller keeps the native input strings alive during render.
    unsafe fn render(
        self,
        profiles: &Profiles,
        _services: &Services,
        tier: c_int,
        access: c_int,
    ) -> Option<Rendered> {
        let tier = GraphTier::try_from(tier).ok()?;
        let access = GraphAccess::try_from(access).ok()?;
        let content = match self {
            Self::Agent => {
                let dialect = GraphDialect::try_from(profiles.dialect).ok()?;
                // SAFETY: The installer supplies a readable C string or NULL.
                let binary = unsafe { profile_binary(profiles) };
                render_graph_profile(dialect, tier, access, binary)
            }
            Self::Prompt => Some(render_graph_prompt(tier, access)),
        };
        Rendered::new(content)
    }

    // SAFETY: The caller keeps the native input strings alive during render.
    unsafe fn released(
        self,
        profiles: &Profiles,
        _services: &Services,
        tier: c_int,
        access: c_int,
    ) -> Vec<Rendered> {
        let (Ok(tier), Ok(access)) =
            (GraphTier::try_from(tier), GraphAccess::try_from(access))
        else {
            return Vec::new();
        };
        let mut versions = Vec::new();
        let mut keep = |content| versions.extend(Rendered::new(content));
        let alternate = if access == GraphAccess::Direct {
            GraphAccess::Handoff
        } else {
            GraphAccess::Direct
        };
        match self {
            Self::Prompt => keep(Some(render_graph_prompt_legacy(tier, access))),
            Self::Agent => {
                let Ok(dialect) = GraphDialect::try_from(profiles.dialect)
                else {
                    return versions;
                };
                // SAFETY: The installer supplies a readable C string or NULL.
                let binary = unsafe { profile_binary(profiles) };
                keep(render_graph_profile(dialect, tier, alternate, binary));
                keep(render_graph_profile_legacy(dialect, tier, access, binary));
                keep(render_graph_profile_legacy(
                    dialect, tier, alternate, binary,
                ));
                if dialect == GraphDialect::Codex
                    && access == GraphAccess::Direct
                {
                    keep(render_graph_profile_codex_rc1(tier));
                }
                if dialect == GraphDialect::Opencode {
                    keep(render_graph_profile_opencode_v0108(tier, access));
                    keep(render_graph_profile_opencode_v0108(tier, alternate));
                }
            }
        }
        versions
    }
}

unsafe fn profile_binary(profiles: &Profiles) -> Option<&str> {
    if profiles.binary_path.is_null() {
        None
    } else {
        // SAFETY: The installer owns a NUL-terminated binary path.
        unsafe { CStr::from_ptr(profiles.binary_path) }
            .to_str()
            .ok()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_tiered_profiles(
    profiles: &Profiles,
    services: &Services,
    action: Action,
    prompts: bool,
    out: *mut c_void,
) {
    // SAFETY: The installer owns the input strings and callbacks for this call.
    // The editor borrows the current and released renderings synchronously.
    unsafe {
        let mut out = FileStream(out);
        let mut write_stdout = |parts: &[&[u8]]| {
            // Match a single printf to the inherited CRT stream.
            let _ = out.write_all(&parts.concat());
        };
        let document = if prompts {
            Document::Prompt
        } else {
            Document::Agent
        };
        let kind = document.kind();
        let [path_op, render_op, install_op, uninstall_op] =
            document.operations();
        let label = CStr::from_ptr(profiles.label).to_bytes();
        let verify = if profiles.verify_path.is_null() {
            b"".as_slice()
        } else {
            CStr::from_ptr(profiles.verify_path).to_bytes()
        };
        let uninstalling = action.uninstalling();
        let error = |operation: &CStr, path| {
            (services.record_error)(
                uninstalling,
                profiles.label,
                ffi_output::c_str(operation),
                path,
            );
        };
        let access = if !profiles.force_handoff
            && GraphDialect::try_from(profiles.dialect)
                .is_ok_and(graph_dialect_direct_capable)
        {
            DIRECT
        } else {
            HANDOFF
        };

        for tier in TIERS {
            let Ok(graph_tier) = GraphTier::try_from(tier) else {
                error(path_op, profiles.verify_path);
                continue;
            };
            let mut path_buffer = [0; PATH_CAPACITY];
            let slug = graph_tier_slug(graph_tier);

            let Some(path) =
                sibling_path(verify, slug.as_bytes(), &mut path_buffer)
            else {
                error(path_op, profiles.verify_path);
                continue;
            };
            let path_ptr = ffi_output::c_str(path);
            let path = path.to_bytes();
            let kind_bytes = kind.to_bytes();

            match action {
                Action::Plan => (services.record_plan)(
                    profiles.label,
                    ffi_output::c_str(kind),
                    path_ptr,
                ),
                Action::PreviewInstall => {
                    write_stdout(&[b"  ", kind_bytes, b": ", path, b"\n"])
                }
                Action::PreviewUninstall => write_stdout(&[
                    b"  ",
                    label,
                    b" ",
                    kind_bytes,
                    b": would remove owned profile ",
                    path,
                    b"\n",
                ]),
                Action::Install | Action::Uninstall => {
                    let Some(current) =
                        document.render(profiles, services, tier, access)
                    else {
                        error(render_op, path_ptr);
                        continue;
                    };
                    let released =
                        document.released(profiles, services, tier, access);
                    let mut contents: Vec<_> =
                        released.iter().map(Rendered::bytes).collect();
                    if tier == VERIFY
                        && !profiles.legacy_verify_content.is_null()
                    {
                        // SAFETY: the installer passes NULL or a C string.
                        contents.push(
                            CStr::from_ptr(profiles.legacy_verify_content)
                                .to_bytes(),
                        );
                    }
                    let file = text::config_path(path);
                    let result = if uninstalling {
                        text_status(file.and_then(|file| {
                            text::remove_document(
                                file,
                                current.bytes(),
                                &contents,
                            )
                        }))
                    } else if (services.prepare_parent)(path_ptr) {
                        text_status(file.and_then(|file| {
                            text::migrate(file, current.bytes(), &contents, None)
                        }))
                    } else {
                        -1
                    };
                    drop(contents);
                    drop(released);
                    drop(current);

                    if uninstalling {
                        if result < 0 {
                            error(uninstall_op, path_ptr);
                        } else {
                            let message = if result > 0 {
                                b": preserved modified profile ".as_slice()
                            } else {
                                b": removed owned profile "
                            };
                            write_stdout(&[
                                b"  ", label, b" ", kind_bytes, message, path,
                                b"\n",
                            ]);
                        }
                    } else {
                        if result >= 0 {
                            let message = if result > 0 {
                                b": preserved modified profile ".as_slice()
                            } else {
                                b": "
                            };
                            write_stdout(&[
                                b"  ", kind_bytes, message, path, b"\n",
                            ]);
                        }
                        if result != 0 {
                            error(install_op, path_ptr);
                        }
                    }
                }
            }
        }
    }
}
