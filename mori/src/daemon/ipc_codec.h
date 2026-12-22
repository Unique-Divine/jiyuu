/* Private frame header codec entry points for daemon.c. */
#ifndef CBM_DAEMON_IPC_CODEC_H
#define CBM_DAEMON_IPC_CODEC_H

#include "daemon/ipc.h"

bool cbm_daemon_frame_header_decode_bounded(const uint8_t header[CBM_DAEMON_FRAME_HEADER_SIZE],
                                           uint32_t max_payload_length, cbm_daemon_frame_t *frame);

bool mori_ipc_frame_header_encode(uint8_t out[CBM_DAEMON_FRAME_HEADER_SIZE], int kind,
                                  uint16_t flags, uint32_t length);
bool mori_ipc_frame_header_decode(const uint8_t header[CBM_DAEMON_FRAME_HEADER_SIZE],
                                  uint32_t max_payload_length, uint8_t *kind_out,
                                  uint16_t *flags_out, uint32_t *length_out);

#endif
