#ifndef BIFROST_SHM_H
#define BIFROST_SHM_H

#include <stdint.h>

#define BIFROST_SHM_MAGIC   0x42494652u
#define BIFROST_SHM_VERSION 1u
#define BIFROST_SHM_SIZE    64u

#define BIFROST_MODE_RUN      0u
#define BIFROST_MODE_THROTTLE 1u
#define BIFROST_MODE_PAUSE    2u

#define BIFROST_FLAG_LOW_PRIORITY (1u << 0)

typedef struct BifrostShm {
    uint32_t magic;
    uint32_t version;
    uint32_t mode;
    uint32_t seq;
    uint32_t throttle_delay_us;
    uint32_t flags;
    uint64_t updated_ns;
    uint64_t reserved[4];
} BifrostShm;

_Static_assert(sizeof(BifrostShm) == BIFROST_SHM_SIZE, "BifrostShm must be 64 bytes");

#endif
