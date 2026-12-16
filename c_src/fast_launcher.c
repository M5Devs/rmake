/*
 * fast_launcher.c - zero-overhead process spawning via posix_spawn(3).
 *
 * RMake launches rustc and ninja many times per build. posix_spawnp(3) with
 * POSIX_SPAWN_USEVFORK clones the address space without copying page tables
 * and skips the fork() bookkeeping (atfork handlers, signal-mask copies,
 * duplicated file-descriptor tables) that std::process::Command pays for on
 * every launch. The "p" variant resolves a bare program name through PATH,
 * matching std::process::Command semantics.
 *
 * Two entry points:
 *   rmake_posix_spawn()          - inherit stdio, wait, report the exit code.
 *   rmake_posix_spawn_capture()  - pipe stdout/stderr into heap buffers.
 */

#if defined(_WIN32)

#include <errno.h>
#include <stddef.h>

int rmake_posix_spawn(const char *path, char *const argv[],
                      char *const envp[], int *exit_code) {
    (void)path;
    (void)argv;
    (void)envp;
    (void)exit_code;
    return -ENOSYS;
}

int rmake_posix_spawn_capture(const char *path, char *const argv[],
                              char *const envp[], char **out_stdout,
                              size_t *out_stdout_len, char **out_stderr,
                              size_t *out_stderr_len, int *exit_code) {
    (void)path;
    (void)argv;
    (void)envp;
    (void)out_stdout;
    (void)out_stdout_len;
    (void)out_stderr;
    (void)out_stderr_len;
    (void)exit_code;
    return -ENOSYS;
}

void rmake_free_buffer(char *ptr, size_t len) {
    (void)ptr;
    (void)len;
}

#else

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

/* Growable heap buffer for captured output. */
struct rmake_buffer {
    char *data;
    size_t len;
    size_t cap;
};

static int buffer_append(struct rmake_buffer *buffer, const char *data,
                         size_t len) {
    if (len == 0) {
        return 0;
    }
    if (buffer->len + len > buffer->cap) {
        size_t cap = buffer->cap ? buffer->cap : 4096;
        while (cap < buffer->len + len) {
            cap *= 2;
        }
        char *grown = realloc(buffer->data, cap);
        if (grown == NULL) {
            return -ENOMEM;
        }
        buffer->data = grown;
        buffer->cap = cap;
    }
    memcpy(buffer->data + buffer->len, data, len);
    buffer->len += len;
    return 0;
}

static int status_to_code(int status) {
    if (WIFEXITED(status)) {
        return WEXITSTATUS(status);
    }
    if (WIFSIGNALED(status)) {
        return 128 + WTERMSIG(status);
    }
    return -1;
}

/* Reset every signal to its default disposition and clear the mask, matching
 * what std::process::Command does before exec. */
static int prepare_attributes(posix_spawnattr_t *attr) {
    sigset_t empty;
    if (posix_spawnattr_init(attr) != 0) {
        return -ENOMEM;
    }
    sigemptyset(&empty);
    posix_spawnattr_setsigdefault(attr, &empty);
    posix_spawnattr_setsigmask(attr, &empty);
    int flags = POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK;
#ifdef POSIX_SPAWN_USEVFORK
    flags |= POSIX_SPAWN_USEVFORK;
#endif
    return posix_spawnattr_setflags(attr, flags);
}

/* Merge "KEY=VALUE" overrides over `environ`, matching Command::env semantics:
 * inherited variables survive unless an override names the same key. Returns
 * NULL when there is nothing to merge, in which case the caller passes
 * `environ` straight through. */
static char **merge_env(char *const overrides[], size_t override_count) {
    if (overrides == NULL || override_count == 0) {
        return NULL;
    }
    size_t environ_count = 0;
    while (environ[environ_count] != NULL) {
        environ_count++;
    }
    char **merged = malloc((environ_count + override_count + 1) * sizeof(char *));
    if (merged == NULL) {
        return NULL;
    }
    size_t count = 0;
    for (size_t i = 0; i < environ_count; i++) {
        merged[count++] = environ[i];
    }
    for (size_t i = 0; i < override_count; i++) {
        const char *entry = overrides[i];
        const char *equals = strchr(entry, '=');
        if (equals == NULL) {
            continue;
        }
        size_t key_len = (size_t)(equals - entry);
        size_t slot = count;
        for (size_t j = 0; j < count; j++) {
            if (strncmp(merged[j], entry, key_len) == 0 &&
                merged[j][key_len] == '=') {
                slot = j;
                break;
            }
        }
        if (slot == count) {
            count++;
        }
        merged[slot] = (char *)entry;
    }
    merged[count] = NULL;
    return merged;
}

static size_t count_entries(char *const entries[]) {
    size_t count = 0;
    if (entries != NULL) {
        while (entries[count] != NULL) {
            count++;
        }
    }
    return count;
}

int rmake_posix_spawn(const char *path, char *const argv[],
                      char *const envp[], int *exit_code) {
    if (path == NULL || argv == NULL || exit_code == NULL) {
        return -EINVAL;
    }
    posix_spawnattr_t attr;
    int rc = prepare_attributes(&attr);
    if (rc != 0) {
        return rc;
    }
    pid_t pid = -1;
    char **merged = merge_env(envp, count_entries(envp));
    rc = posix_spawnp(&pid, path, NULL, &attr, argv,
                      merged != NULL ? merged : environ);
    free(merged);
    posix_spawnattr_destroy(&attr);
    if (rc != 0) {
        return -rc;
    }
    int status = 0;
    for (;;) {
        if (waitpid(pid, &status, 0) >= 0) {
            break;
        }
        if (errno != EINTR) {
            return -errno;
        }
    }
    *exit_code = status_to_code(status);
    return 0;
}

/* Read everything currently available; set *eof when the writer hung up. */
static int drain_fd(int fd, struct rmake_buffer *buffer, int *eof) {
    char chunk[65536];
    for (;;) {
        ssize_t got = read(fd, chunk, sizeof(chunk));
        if (got > 0) {
            int rc = buffer_append(buffer, chunk, (size_t)got);
            if (rc != 0) {
                return rc;
            }
            continue;
        }
        if (got == 0) {
            *eof = 1;
            return 0;
        }
        if (errno == EINTR) {
            continue;
        }
        if (errno == EAGAIN || errno == EWOULDBLOCK) {
            return 0;
        }
        return -errno;
    }
}

int rmake_posix_spawn_capture(const char *path, char *const argv[],
                              char *const envp[], char **out_stdout,
                              size_t *out_stdout_len, char **out_stderr,
                              size_t *out_stderr_len, int *exit_code) {
    if (path == NULL || argv == NULL || exit_code == NULL ||
        out_stdout == NULL || out_stdout_len == NULL || out_stderr == NULL ||
        out_stderr_len == NULL) {
        return -EINVAL;
    }

    int out_pipe[2] = {-1, -1};
    int err_pipe[2] = {-1, -1};
    if (pipe(out_pipe) != 0) {
        return -errno;
    }
    if (pipe(err_pipe) != 0) {
        int err = errno;
        close(out_pipe[0]);
        close(out_pipe[1]);
        return -err;
    }
    for (int i = 0; i < 2; i++) {
        fcntl(out_pipe[i], F_SETFD, FD_CLOEXEC);
        fcntl(err_pipe[i], F_SETFD, FD_CLOEXEC);
    }

    posix_spawn_file_actions_t actions;
    if (posix_spawn_file_actions_init(&actions) != 0) {
        close(out_pipe[0]);
        close(out_pipe[1]);
        close(err_pipe[0]);
        close(err_pipe[1]);
        return -ENOMEM;
    }
    /* Match std::process::Command::output(): no stdin, piped stdio. */
    posix_spawn_file_actions_addopen(&actions, STDIN_FILENO, "/dev/null",
                                     O_RDONLY, 0);
    posix_spawn_file_actions_adddup2(&actions, out_pipe[1], STDOUT_FILENO);
    posix_spawn_file_actions_adddup2(&actions, err_pipe[1], STDERR_FILENO);
    posix_spawn_file_actions_addclose(&actions, out_pipe[0]);
    posix_spawn_file_actions_addclose(&actions, err_pipe[0]);

    posix_spawnattr_t attr;
    int rc = prepare_attributes(&attr);
    if (rc != 0) {
        posix_spawn_file_actions_destroy(&actions);
        close(out_pipe[0]);
        close(out_pipe[1]);
        close(err_pipe[0]);
        close(err_pipe[1]);
        return rc;
    }

    pid_t pid = -1;
    char **merged = merge_env(envp, count_entries(envp));
    rc = posix_spawnp(&pid, path, &actions, &attr, argv,
                      merged != NULL ? merged : environ);
    free(merged);
    posix_spawnattr_destroy(&attr);
    posix_spawn_file_actions_destroy(&actions);
    close(out_pipe[1]);
    close(err_pipe[1]);
    if (rc != 0) {
        close(out_pipe[0]);
        close(err_pipe[0]);
        return -rc;
    }

    /* Non-blocking drains so a child filling one pipe cannot deadlock while
     * the parent waits on the other. */
    fcntl(out_pipe[0], F_SETFL, fcntl(out_pipe[0], F_GETFL, 0) | O_NONBLOCK);
    fcntl(err_pipe[0], F_SETFL, fcntl(err_pipe[0], F_GETFL, 0) | O_NONBLOCK);

    struct rmake_buffer out = {NULL, 0, 0};
    struct rmake_buffer err = {NULL, 0, 0};
    int read_error = 0;
    int open_fds = 2;

    while (open_fds > 0) {
        struct pollfd fds[2];
        int nfds = 0;
        if (out_pipe[0] >= 0) {
            fds[nfds].fd = out_pipe[0];
            fds[nfds].events = POLLIN;
            fds[nfds].revents = 0;
            nfds++;
        }
        if (err_pipe[0] >= 0) {
            fds[nfds].fd = err_pipe[0];
            fds[nfds].events = POLLIN;
            fds[nfds].revents = 0;
            nfds++;
        }
        if (poll(fds, (nfds_t)nfds, -1) < 0) {
            if (errno == EINTR) {
                continue;
            }
            read_error = -errno;
            break;
        }
        for (int i = 0; i < nfds; i++) {
            if (fds[i].revents == 0) {
                continue;
            }
            int fd = fds[i].fd;
            int is_stdout = (fd == out_pipe[0]);
            int eof = 0;
            int rc_drain = drain_fd(fd, is_stdout ? &out : &err, &eof);
            if (rc_drain != 0 && read_error == 0) {
                read_error = rc_drain;
            }
            if (eof || rc_drain != 0) {
                close(fd);
                if (is_stdout) {
                    out_pipe[0] = -1;
                } else {
                    err_pipe[0] = -1;
                }
                open_fds--;
            }
        }
    }

    if (out_pipe[0] >= 0) {
        close(out_pipe[0]);
    }
    if (err_pipe[0] >= 0) {
        close(err_pipe[0]);
    }

    int status = 0;
    for (;;) {
        if (waitpid(pid, &status, 0) >= 0) {
            break;
        }
        if (errno != EINTR) {
            if (read_error == 0) {
                read_error = -errno;
            }
            break;
        }
    }

    if (read_error != 0) {
        free(out.data);
        free(err.data);
        return read_error;
    }
    *out_stdout = out.data;
    *out_stdout_len = out.len;
    *out_stderr = err.data;
    *out_stderr_len = err.len;
    *exit_code = status_to_code(status);
    return 0;
}

void rmake_free_buffer(char *ptr, size_t len) {
    (void)len;
    free(ptr);
}

#endif
