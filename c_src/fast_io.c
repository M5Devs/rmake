/*
 * fast_io.c - memory-mapped zero-copy file inspection and a 64-bit block hash.
 *
 * RMake fingerprints every source file to resolve cache keys. Reading a file
 * into a heap buffer costs a copy and an allocation; mapping it read-only and
 * hashing straight out of the page cache does not. The hash is XXH64 with a
 * zero seed: a 32-byte-per-iteration block hash with a full avalanche finish,
 * fast enough for microsecond fingerprints and strong enough to key a build
 * cache.
 */

#if defined(_WIN32)

#include <errno.h>
#include <stddef.h>
#include <stdint.h>

int rmake_mmap_file(const char *path, const char **out_ptr, size_t *out_len) {
    (void)path;
    (void)out_ptr;
    (void)out_len;
    return -ENOSYS;
}

void rmake_munmap_file(const char *ptr, size_t len) {
    (void)ptr;
    (void)len;
}

uint64_t rmake_fast_hash(const char *data, size_t len) {
    (void)data;
    (void)len;
    return 0;
}

#else

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define RMAKE_PRIME64_1 11400714785074694791ULL
#define RMAKE_PRIME64_2 14029467366897019727ULL
#define RMAKE_PRIME64_3 1609587929392839161ULL
#define RMAKE_PRIME64_4 9650029242287828579ULL
#define RMAKE_PRIME64_5 2870177450012600261ULL

static const char rmake_empty_file[1] = {0};

int rmake_mmap_file(const char *path, const char **out_ptr, size_t *out_len) {
    if (path == NULL || out_ptr == NULL || out_len == NULL) {
        return -EINVAL;
    }
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return -errno;
    }
    struct stat info;
    if (fstat(fd, &info) != 0) {
        int err = errno;
        close(fd);
        return -err;
    }
    if (!S_ISREG(info.st_mode)) {
        close(fd);
        return -EINVAL;
    }
    size_t len = (size_t)info.st_size;
    if (len == 0) {
        close(fd);
        *out_ptr = rmake_empty_file;
        *out_len = 0;
        return 0;
    }
    void *map = mmap(NULL, len, PROT_READ, MAP_PRIVATE, fd, 0);
    int err = errno;
    close(fd);
    if (map == MAP_FAILED) {
        return -err;
    }
    *out_ptr = (const char *)map;
    *out_len = len;
    return 0;
}

void rmake_munmap_file(const char *ptr, size_t len) {
    if (ptr != NULL && len > 0) {
        munmap((void *)ptr, len);
    }
}

static uint64_t rotl64(uint64_t value, int bits) {
    return (value << bits) | (value >> (64 - bits));
}

static uint64_t read64(const unsigned char *data) {
    uint64_t value;
    memcpy(&value, data, sizeof(value));
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
    value = __builtin_bswap64(value);
#endif
    return value;
}

static uint32_t read32(const unsigned char *data) {
    uint32_t value;
    memcpy(&value, data, sizeof(value));
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
    value = __builtin_bswap32(value);
#endif
    return value;
}

static uint64_t round64(uint64_t acc, uint64_t input) {
    acc += input * RMAKE_PRIME64_2;
    acc = rotl64(acc, 31);
    acc *= RMAKE_PRIME64_1;
    return acc;
}

static uint64_t merge64(uint64_t acc, uint64_t value) {
    acc ^= round64(0, value);
    acc = acc * RMAKE_PRIME64_1 + RMAKE_PRIME64_4;
    return acc;
}

uint64_t rmake_fast_hash(const char *data, size_t len) {
    const unsigned char *cursor = (const unsigned char *)data;
    const unsigned char *end = cursor + len;
    uint64_t hash;

    if (len >= 32) {
        const unsigned char *limit = end - 32;
        uint64_t v1 = RMAKE_PRIME64_1 + RMAKE_PRIME64_2;
        uint64_t v2 = RMAKE_PRIME64_2;
        uint64_t v3 = 0;
        uint64_t v4 = 0 - RMAKE_PRIME64_1;
        do {
            v1 = round64(v1, read64(cursor));
            cursor += 8;
            v2 = round64(v2, read64(cursor));
            cursor += 8;
            v3 = round64(v3, read64(cursor));
            cursor += 8;
            v4 = round64(v4, read64(cursor));
            cursor += 8;
        } while (cursor <= limit);
        hash = rotl64(v1, 1) + rotl64(v2, 7) + rotl64(v3, 12) + rotl64(v4, 18);
        hash = merge64(hash, v1);
        hash = merge64(hash, v2);
        hash = merge64(hash, v3);
        hash = merge64(hash, v4);
    } else {
        hash = RMAKE_PRIME64_5;
    }

    hash += (uint64_t)len;

    while (cursor + 8 <= end) {
        hash ^= round64(0, read64(cursor));
        hash = rotl64(hash, 27) * RMAKE_PRIME64_1 + RMAKE_PRIME64_4;
        cursor += 8;
    }
    if (cursor + 4 <= end) {
        hash ^= (uint64_t)read32(cursor) * RMAKE_PRIME64_1;
        hash = rotl64(hash, 23) * RMAKE_PRIME64_2 + RMAKE_PRIME64_3;
        cursor += 4;
    }
    while (cursor < end) {
        hash ^= (uint64_t)(*cursor) * RMAKE_PRIME64_5;
        hash = rotl64(hash, 11) * RMAKE_PRIME64_1;
        cursor++;
    }

    hash ^= hash >> 33;
    hash *= RMAKE_PRIME64_2;
    hash ^= hash >> 29;
    hash *= RMAKE_PRIME64_3;
    hash ^= hash >> 32;
    return hash;
}

#endif
