/*
 * Keep the installer and native test callers on the same root-registration
 * scope as the Rust config editors. Target operations are exported by Rust.
 */
#include "cli/config_edit_path.h"

int cbm_rust_config_edit_path_follow_add_root(const char *root);
void cbm_rust_config_edit_path_follow_clear(void);
int cbm_rust_config_edit_path_refusal(const char *path, char *out, size_t out_size);

int cbm_config_edit_path_follow_add_root(const char *root) {
    return cbm_rust_config_edit_path_follow_add_root(root);
}

void cbm_config_edit_path_follow_clear(void) {
    cbm_rust_config_edit_path_follow_clear();
}

int cbm_config_edit_path_refusal(const char *path, char *out, size_t out_size) {
    return cbm_rust_config_edit_path_refusal(path, out, out_size);
}

#ifdef CBM_CONFIG_EDIT_PATH_ENABLE_TEST_API
void cbm_rust_config_edit_path_set_invoking_uid_for_test(unsigned uid, int set);
void cbm_rust_config_edit_path_set_identity_skew_for_test(int set);

void cbm_config_edit_path_set_invoking_uid_for_test(unsigned uid, int set) {
    cbm_rust_config_edit_path_set_invoking_uid_for_test(uid, set);
}

void cbm_config_edit_path_set_identity_skew_for_test(int set) {
    cbm_rust_config_edit_path_set_identity_skew_for_test(set);
}
#endif
