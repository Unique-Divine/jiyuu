/*
 * application_internal.h — Private daemon application test seams.
 */
#ifndef CBM_DAEMON_APPLICATION_INTERNAL_H
#define CBM_DAEMON_APPLICATION_INTERNAL_H

#include "daemon/application.h"

#include <stdbool.h>
#include <stddef.h>

/* Park every new job thread before its first pre-start cancel check while
 * held. This makes the cancel-wins-before-worker-start interleaving — which
 * otherwise needs a descheduled thread on a loaded runner — reproducible by
 * construction: hold, subscribe, cancel, observe CANCELLED, release, then
 * assert the worker was never started and its ops were never invoked. */
void cbm_daemon_application_hold_job_before_start_for_test(bool hold);

/* Completed background-initialize passes (auto-index admission tail).
 * Waiting for a delta here replaces sleep-then-assert negatives. */
int cbm_daemon_application_background_initializes_for_test(void);

#endif /* CBM_DAEMON_APPLICATION_INTERNAL_H */
