/*
 * config_editors.h — The config editor entry points the fuzz harness calls.
 *
 * The editors are Rust (src/cli/config_json_like, config_toml_edit and
 * config_yaml_edit). src/cli/config_fuzz_abi.rs exports these six functions
 * in the test archive for cbm_fuzz.c and for no other caller.
 *
 * Each edit returns 0 on success and -1 on invalid input, an unsafe file or
 * an I/O error. The YAML edits also return 1 when they leave a foreign entry
 * in place.
 */
#ifndef CBM_FUZZ_CONFIG_EDITORS_H
#define CBM_FUZZ_CONFIG_EDITORS_H

#include <stddef.h>

/* Insert or replace entry_key inside the object at object_path. */
int cbm_json_like_upsert_entry(const char *file_path, const char *const *object_path,
                               size_t path_len, const char *entry_key, const char *entry_json);

/* Returns 0 with malloc-owned content, 1 when the file is missing, and -1 for
 * an unsafe file or an I/O error. */
int cbm_json_like_read_document(const char *file_path, char **content_out, size_t *length_out);

int cbm_toml_upsert_managed_block(const char *file_path, const char *begin_marker,
                                  const char *end_marker, const char *block);
int cbm_toml_remove_managed_block(const char *file_path, const char *begin_marker,
                                  const char *end_marker);

int cbm_yaml_upsert_mapping_entry(const char *file_path, const char *section_key,
                                  const char *entry_key, const char *entry_block);
int cbm_yaml_remove_mapping_entry(const char *file_path, const char *section_key,
                                  const char *entry_key);

#endif /* CBM_FUZZ_CONFIG_EDITORS_H */
