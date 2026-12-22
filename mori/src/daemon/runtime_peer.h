/*
 * runtime_peer.h — Checks that src/daemon/runtime/ (Rust) makes in C: a
 * HELLO's version and build, and the executable image of a peer process.
 */
#ifndef CBM_DAEMON_RUNTIME_PEER_H
#define CBM_DAEMON_RUNTIME_PEER_H

#include "daemon/service.h"

#include <stdbool.h>
#include <stdint.h>

/* The daemon's own executable image and the verified copies of it. Every
 * function below locks it as needed. */
typedef struct mori_daemon_peer_images mori_daemon_peer_images_t;

/* Compares only versions and builds. */
cbm_daemon_hello_status_t mori_daemon_rendezvous_compare(const char *active_version,
                                                         const char *active_build,
                                                         const char *requested_version,
                                                         const char *requested_build,
                                                         cbm_daemon_conflict_t *conflict_out);

/* Returns NULL unless this process runs the build it names. */
mori_daemon_peer_images_t *mori_daemon_peer_images_new(const char *build_fingerprint);
void mori_daemon_peer_images_free(mori_daemon_peer_images_t *images);

/* Decides whether a client whose HELLO matched may join, and logs a refusal. */
bool mori_daemon_peer_image_admit(mori_daemon_peer_images_t *images, uint64_t process_id,
                                  const char *requested_build);

/* True when the process runs the build it claims, which may be another one. */
bool mori_daemon_peer_image_matches_claim(mori_daemon_peer_images_t *images, uint64_t process_id,
                                          const char *claimed_build);

#endif /* CBM_DAEMON_RUNTIME_PEER_H */
