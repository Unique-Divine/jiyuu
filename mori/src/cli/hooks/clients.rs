//! Hooks for the other clients: Gemini, Qwen, Qoder, Kimi, GitLab, Devin,
//! Hermes, Codex, Factory and Augment.

use super::{HookResult, Ownership};

pub const GEMINI_HOOK_TIMEOUT_MS: i32 = 5000;
pub const AUGMENT_HOOK_TIMEOUT_MS: i32 = 5000;

pub fn upsert_qoder_context_hook(
    settings_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn remove_qoder_context_hook(
    settings_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn upsert_kimi_context_hook(
    config_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn remove_kimi_context_hook(config_path: &str) -> HookResult {
    todo!()
}

pub fn upsert_gitlab_session_hook(
    hooks_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn remove_gitlab_session_hook(
    hooks_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

/// Write the Devin hooks. `include_session_start` is false when Devin also
/// loads a Claude settings file that already carries our SessionStart hook.
pub fn upsert_devin_context_hooks(
    config_path: &str,
    binary_path: &str,
    include_session_start: bool,
) -> HookResult {
    todo!()
}

pub fn remove_devin_context_hooks(
    config_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn remove_devin_session_hook(
    config_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

/// Write the Hermes `hooks.pre_llm_call` item. `Foreign` means an item with
/// our id exists in a shape we did not write, and it was left alone.
pub fn upsert_hermes_context_hook(
    config_path: &str,
    binary_path: &str,
) -> HookResult<Ownership> {
    todo!()
}

/// Remove the Hermes item, and the `pre_llm_call` key when that leaves it
/// empty.
pub fn remove_hermes_context_hook(
    config_path: &str,
    binary_path: &str,
) -> HookResult<Ownership> {
    todo!()
}

pub fn upsert_gemini_hooks(settings_path: &str) -> HookResult {
    todo!()
}

pub fn remove_gemini_hooks(settings_path: &str) -> HookResult {
    todo!()
}

/// The C compiles this for POSIX only; the caller keeps that condition.
pub fn upsert_gemini_coverage_hook(
    settings_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn remove_gemini_coverage_hook(
    settings_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn upsert_gemini_session_hooks(settings_path: &str) -> HookResult {
    todo!()
}

pub fn remove_gemini_session_hooks(settings_path: &str) -> HookResult {
    todo!()
}

/// SessionStart and SubagentStart with one command. Codex and Qwen use it.
pub fn upsert_paired_lifecycle_hooks_json(
    settings_path: &str,
    command: &str,
    command_windows: Option<&str>,
    shell: Option<&str>,
    timeout: i32,
) -> HookResult {
    todo!()
}

pub fn remove_paired_lifecycle_hooks_json(
    settings_path: &str,
    canonical_command: &str,
) -> HookResult {
    todo!()
}

pub fn upsert_qwen_lifecycle_hooks(
    settings_path: &str,
    binary_path: &str,
    windows: bool,
) -> HookResult {
    todo!()
}

pub fn remove_qwen_lifecycle_hooks(
    settings_path: &str,
    binary_path: &str,
    windows: bool,
) -> HookResult {
    todo!()
}

pub fn upsert_codex_pretool_hooks_json(
    settings_path: &str,
    command: &str,
    command_windows: Option<&str>,
) -> HookResult {
    todo!()
}

pub fn remove_codex_pretool_hooks_json(
    settings_path: &str,
    canonical_command: &str,
) -> HookResult {
    todo!()
}

pub fn upsert_factory_hooks(
    settings_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn remove_factory_hooks(
    settings_path: &str,
    binary_path: &str,
) -> HookResult {
    todo!()
}

pub fn upsert_augment_session_hook(
    settings_path: &str,
    script_path: &str,
) -> HookResult {
    todo!()
}

pub fn remove_augment_session_hook(
    settings_path: &str,
    script_path: &str,
) -> HookResult {
    todo!()
}

pub fn upsert_augment_coverage_hook(
    settings_path: &str,
    script_path: &str,
) -> HookResult {
    todo!()
}

pub fn remove_augment_coverage_hook(
    settings_path: &str,
    script_path: &str,
) -> HookResult {
    todo!()
}
