/*
 * fast_fs.c - batch directory traversal.
 *
 * On Linux this issues SYS_getdents64 directly into a 32 KiB buffer, so a
 * whole directory is enumerated in a handful of kernel transitions instead of
 * one readdir(3) plus one stat(2) per entry. The entry type comes from
 * d_type, so callers avoid stat(2) entirely for regular files and
 * directories. Other Unix systems fall back to readdir(3), which still avoids
 * the per-entry stat(2).
 */

#if defined(_WIN32)

#include <errno.h>
#include <stddef.h>

typedef struct rmake_dir_entry {
    char name[256];
    unsigned char kind;
    unsigned char pad[7];
} rmake_dir_entry;

int rmake_list_dir(const char *path, rmake_dir_entry **out_entries,
                   size_t *out_count) {
    (void)path;
    (void)out_entries;
    (void)out_count;
    return -ENOSYS;
}

void rmake_free_dir_entries(rmake_dir_entry *entries) {
    (void)entries;
}

#else

#define _GNU_SOURCE

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#ifdef __linux__
#include <sys/syscall.h>
#endif

#define RMAKE_DT_UNKNOWN 0
#define RMAKE_DT_FILE 1
#define RMAKE_DT_DIR 2
#define RMAKE_DT_LINK 3
#define RMAKE_DT_OTHER 4

#define RMAKE_NAME_MAX 255
#define RMAKE_DIR_BUFFER 32768

typedef struct rmake_dir_entry {
    char name[256];
    unsigned char kind;
    unsigned char pad[7];
} rmake_dir_entry;

#ifdef __linux__
/* Layout of struct linux_dirent64, which glibc does not expose portably. */
struct rmake_dirent64 {
    uint64_t d_ino;
    int64_t d_off;
    unsigned short d_reclen;
    unsigned char d_type;
    char d_name[];
};
#endif

static unsigned char kind_from_dtype(unsigned char dtype) {
    switch (dtype) {
#ifdef DT_REG
    case DT_REG:
        return RMAKE_DT_FILE;
#endif
#ifdef DT_DIR
    case DT_DIR:
        return RMAKE_DT_DIR;
#endif
#ifdef DT_LNK
    case DT_LNK:
        return RMAKE_DT_LINK;
#endif
#ifdef DT_UNKNOWN
    case DT_UNKNOWN:
        return RMAKE_DT_UNKNOWN;
#endif
    default:
        return RMAKE_DT_OTHER;
    }
}

static int is_dot_entry(const char *name) {
    return name[0] == '.' &&
           (name[1] == '\0' || (name[1] == '.' && name[2] == '\0'));
}

static int push_entry(rmake_dir_entry **entries, size_t *count, size_t *cap,
                      const char *name, unsigned char kind) {
    if (*count == *cap) {
        size_t grown_cap = *cap ? *cap * 2 : 64;
        rmake_dir_entry *grown =
            realloc(*entries, grown_cap * sizeof(rmake_dir_entry));
        if (grown == NULL) {
            return -ENOMEM;
        }
        *entries = grown;
        *cap = grown_cap;
    }
    rmake_dir_entry *entry = &(*entries)[*count];
    size_t len = strlen(name);
    if (len > RMAKE_NAME_MAX) {
        len = RMAKE_NAME_MAX;
    }
    memcpy(entry->name, name, len);
    entry->name[len] = '\0';
    memset(entry->pad, 0, sizeof(entry->pad));
    entry->kind = kind;
    (*count)++;
    return 0;
}

int rmake_list_dir(const char *path, rmake_dir_entry **out_entries,
                   size_t *out_count) {
    if (path == NULL || out_entries == NULL || out_count == NULL) {
        return -EINVAL;
    }

    rmake_dir_entry *entries = NULL;
    size_t count = 0;
    size_t cap = 0;

#ifdef __linux__
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (fd < 0) {
        return -errno;
    }
    char buffer[RMAKE_DIR_BUFFER];
    for (;;) {
        long got = syscall(SYS_getdents64, fd, buffer, sizeof(buffer));
        if (got < 0) {
            if (errno == EINTR) {
                continue;
            }
            int err = errno;
            free(entries);
            close(fd);
            return -err;
        }
        if (got == 0) {
            break;
        }
        long offset = 0;
        while (offset < got) {
            struct rmake_dirent64 *raw =
                (struct rmake_dirent64 *)(buffer + offset);
            if (raw->d_reclen == 0) {
                break;
            }
            offset += raw->d_reclen;
            if (is_dot_entry(raw->d_name)) {
                continue;
            }
            int rc = push_entry(&entries, &count, &cap, raw->d_name,
                                kind_from_dtype(raw->d_type));
            if (rc != 0) {
                free(entries);
                close(fd);
                return rc;
            }
        }
    }
    close(fd);
#else
    DIR *dir = opendir(path);
    if (dir == NULL) {
        return -errno;
    }
    for (;;) {
        errno = 0;
        struct dirent *raw = readdir(dir);
        if (raw == NULL) {
            if (errno != 0) {
                int err = errno;
                free(entries);
                closedir(dir);
                return -err;
            }
            break;
        }
        if (is_dot_entry(raw->d_name)) {
            continue;
        }
        int rc = push_entry(&entries, &count, &cap, raw->d_name,
                            kind_from_dtype(raw->d_type));
        if (rc != 0) {
            free(entries);
            closedir(dir);
            return rc;
        }
    }
    closedir(dir);
#endif

    *out_entries = entries;
    *out_count = count;
    return 0;
}

void rmake_free_dir_entries(rmake_dir_entry *entries) {
    free(entries);
}

#endif
