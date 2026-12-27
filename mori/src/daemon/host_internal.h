/*
 * host_internal.h — Private daemon-host test seams.
 */
#ifndef CBM_DAEMON_HOST_INTERNAL_H
#define CBM_DAEMON_HOST_INTERNAL_H

#include <stdbool.h>
/* Exercise the production HTTP schedule/create/cancel adapter with an injected
 * create failure. The callback verifies free is refused while SCHEDULED; after
 * the failure, the adapter must cancel so the final free succeeds. */
bool cbm_daemon_host_http_thread_create_failure_lifecycle_for_test(void);

#endif /* CBM_DAEMON_HOST_INTERNAL_H */
