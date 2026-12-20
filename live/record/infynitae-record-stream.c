/*
 * infynitae-record-stream: captures frames with wlr-screencopy and writes raw video to stdout
 * for infynitae-recorder's ffmpeg pipeline.
 */

#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdatomic.h>
#include <pthread.h>
#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include <signal.h>
#include <time.h>
#include <poll.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/wait.h>

#include <wayland-client.h>
#include "wlr-screencopy-protocol.h"

#define DEFAULT_FPS 60

typedef struct {
    struct wl_display *display;
    struct wl_registry *registry;
    struct wl_shm *shm;
    struct wl_output *output;
    struct zwlr_screencopy_manager_v1 *manager;

    int width;
    int height;
    int stride;
    uint32_t format;

    int initial_width;
    int initial_height;

    int target_output_idx;
    int current_output_idx;

    int shm_fd[2];
    void *shm_data[2];
    size_t shm_size[2];
    struct wl_buffer *wl_buffer[2];
    int current_buf;
    /* index (0 or 1) of the latest completed frame, or -1 before the first frame arrives */
    int last_ready;

    atomic_bool running;
    bool frame_pending;
    struct zwlr_screencopy_frame_v1 *pending_frame;
    /* the bound zwlr_screencopy_manager_v1 version (copy_with_damage is v2, buffer_done is v3) */
    uint32_t manager_version;
    /* this frame's buffer is chosen: the compositor sends one `buffer` event per format it
       offers, and a frame may be copied only once (the protocol's already_used error) */
    bool have_buffer;
    int target_fps;
    int64_t next_emit_ns;
    int64_t retry_after_ns;

    int pipe_fd;

    /* Dedicated pipe-writer thread so encoder backpressure drops frames instead of
       stalling the Wayland event loop. */
    pthread_mutex_t write_mu;
    pthread_cond_t write_cv;
    pthread_t writer_thread;
    bool writer_started;
    bool write_busy;
    bool write_stop;
    bool write_err;
    uint8_t *write_buf;
    size_t write_buf_cap;
    size_t write_len;
} RecorderState;

static RecorderState state;
static bool info_only = false;

static int create_shm_buffer(RecorderState *s, int idx, size_t size) {
    if (s->wl_buffer[idx]) {
        wl_buffer_destroy(s->wl_buffer[idx]);
        s->wl_buffer[idx] = NULL;
    }
    if (s->shm_data[idx]) {
        munmap(s->shm_data[idx], s->shm_size[idx]);
        s->shm_data[idx] = NULL;
    }
    if (s->shm_fd[idx] >= 0) {
        close(s->shm_fd[idx]);
        s->shm_fd[idx] = -1;
    }

    int fd = memfd_create("infynitae-screencopy", MFD_CLOEXEC);
    if (fd < 0) {
        perror("memfd_create");
        return -1;
    }
    if (ftruncate(fd, size) < 0) {
        perror("ftruncate");
        close(fd);
        return -1;
    }

    void *data = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (data == MAP_FAILED) {
        perror("mmap");
        close(fd);
        return -1;
    }

    struct wl_shm_pool *pool = wl_shm_create_pool(s->shm, fd, size);
    struct wl_buffer *buf = wl_shm_pool_create_buffer(
        pool, 0, s->width, s->height, s->stride, s->format
    );
    wl_shm_pool_destroy(pool);

    s->shm_fd[idx] = fd;
    s->shm_data[idx] = data;
    s->shm_size[idx] = size;
    s->wl_buffer[idx] = buf;
    return 0;
}

static int64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec;
}

static void request_frame(RecorderState *s);

static void issue_copy(RecorderState *s, struct zwlr_screencopy_frame_v1 *frame) {
    /* First frame uses immediate copy so ffmpeg gets pixels right away; later frames wait
       for compositor damage so an idle screen costs zero framebuffer readbacks. */
    if (s->last_ready >= 0 && s->manager_version >= 2) {
        zwlr_screencopy_frame_v1_copy_with_damage(frame, s->wl_buffer[s->current_buf]);
    } else {
        zwlr_screencopy_frame_v1_copy(frame, s->wl_buffer[s->current_buf]);
    }
}

static void *writer_thread_main(void *arg) {
    RecorderState *s = (RecorderState *)arg;
    pthread_mutex_lock(&s->write_mu);
    for (;;) {
        while (!s->write_busy && !s->write_stop) {
            pthread_cond_wait(&s->write_cv, &s->write_mu);
        }
        if (s->write_stop) {
            break;
        }
        uint8_t *buf = s->write_buf;
        size_t len = s->write_len;
        pthread_mutex_unlock(&s->write_mu);

        size_t written = 0;
        bool ok = true;
        while (written < len && atomic_load(&s->running)) {
            ssize_t n = write(s->pipe_fd, buf + written, len - written);
            if (n <= 0) {
                if (n < 0 && errno == EINTR) continue;
                ok = false;
                break;
            }
            written += (size_t)n;
        }

        pthread_mutex_lock(&s->write_mu);
        s->write_busy = false;
        if (!ok) {
            s->write_err = true;
            atomic_store(&s->running, false);
            break;
        }
    }
    pthread_mutex_unlock(&s->write_mu);
    return NULL;
}

static bool write_buffer(RecorderState *s, int idx) {
    if (s->pipe_fd < 0 || idx < 0 || !s->shm_data[idx]) {
        return true;
    }
    size_t row_bytes = (size_t)s->width * 4;
    size_t frame_bytes = row_bytes * (size_t)s->height;

    pthread_mutex_lock(&s->write_mu);
    if (s->write_err) {
        pthread_mutex_unlock(&s->write_mu);
        atomic_store(&s->running, false);
        return false;
    }
    if (s->write_busy) {
        /* Pipe writer is still draining the previous frame: drop this tick rather than
           blocking the Wayland event loop. */
        pthread_mutex_unlock(&s->write_mu);
        return atomic_load(&s->running);
    }
    if (s->write_buf_cap < frame_bytes) {
        uint8_t *grown = realloc(s->write_buf, frame_bytes);
        if (!grown) {
            pthread_mutex_unlock(&s->write_mu);
            atomic_store(&s->running, false);
            return false;
        }
        s->write_buf = grown;
        s->write_buf_cap = frame_bytes;
    }
    if ((size_t)s->stride == row_bytes) {
        memcpy(s->write_buf, s->shm_data[idx], frame_bytes);
    } else {
        /* Stride has driver padding (common on laptops 1366x768, Steam Deck, custom ultrawide):
           strip padding into the staging buffer so FFmpeg receives clean unskewed rawvideo. */
        for (int y = 0; y < s->height; y++) {
            memcpy(s->write_buf + (size_t)y * row_bytes,
                   (const uint8_t *)s->shm_data[idx] + (size_t)y * (size_t)s->stride,
                   row_bytes);
        }
    }
    s->write_len = frame_bytes;
    s->write_busy = true;
    pthread_cond_signal(&s->write_cv);
    pthread_mutex_unlock(&s->write_mu);
    return atomic_load(&s->running);
}

static void frame_buffer(void *data, struct zwlr_screencopy_frame_v1 *frame,
                         uint32_t format, uint32_t width, uint32_t height, uint32_t stride) {
    RecorderState *s = (RecorderState *)data;

    if (info_only) {
        printf("WIDTH=%u\nHEIGHT=%u\nSTRIDE=%u\nFORMAT=%u\n", width, height, stride, format);
        fflush(stdout);
        exit(0);
    }

    /* accept the first supported 32-bit format offered; ignore other formats of the same frame */
    if (s->have_buffer) {
        return;
    }
    if (format != WL_SHM_FORMAT_ARGB8888 && format != WL_SHM_FORMAT_XRGB8888) {
        return;
    }
    if (width == 0 || height == 0 || stride < width * 4) {
        return;
    }
    s->have_buffer = true;

    // Dynamic resolution change detection (e.g. handheld docking, game resolution switch)
    if (s->initial_width == 0) {
        s->initial_width = (int)width;
        s->initial_height = (int)height;
    } else if ((int)width != s->initial_width || (int)height != s->initial_height) {
        fprintf(stderr, "[infynitae-record] Output geometry changed (%dx%d -> %ux%u). Exiting to allow supervisor restart.\n",
                s->initial_width, s->initial_height, width, height);
        s->running = false;
        s->pending_frame = NULL;
        s->frame_pending = false;
        zwlr_screencopy_frame_v1_destroy(frame);
        return;
    }

    s->format = format;
    s->width = (int)width;
    s->height = (int)height;
    s->stride = (int)stride;

    size_t size = (size_t)stride * height;
    if (s->shm_size[0] != size || s->shm_size[1] != size) {
        if (create_shm_buffer(s, 0, size) < 0 || create_shm_buffer(s, 1, size) < 0) {
            fprintf(stderr, "[infynitae-record] Failed to allocate screencopy shared-memory buffers.\n");
            s->running = false;
            s->pending_frame = NULL;
            s->frame_pending = false;
            zwlr_screencopy_frame_v1_destroy(frame);
            return;
        }
        s->last_ready = -1;
    }

    /* from v3 the copy waits for buffer_done, the end of the list of formats */
    if (s->manager_version < 3) {
        issue_copy(s, frame);
    }
}

static void frame_flags(void *data, struct zwlr_screencopy_frame_v1 *frame, uint32_t flags) {
    (void)data; (void)frame; (void)flags;
}

static void frame_ready(void *data, struct zwlr_screencopy_frame_v1 *frame,
                        uint32_t tv_sec_hi, uint32_t tv_sec_lo, uint32_t tv_nsec) {
    (void)tv_sec_hi; (void)tv_sec_lo; (void)tv_nsec;
    RecorderState *s = (RecorderState *)data;

    zwlr_screencopy_frame_v1_destroy(frame);
    s->pending_frame = NULL;
    s->frame_pending = false;
    s->last_ready = s->current_buf;
    s->current_buf = 1 - s->current_buf;
}

static void frame_failed(void *data, struct zwlr_screencopy_frame_v1 *frame) {
    RecorderState *s = (RecorderState *)data;
    zwlr_screencopy_frame_v1_destroy(frame);
    s->pending_frame = NULL;
    s->frame_pending = false;
    s->retry_after_ns = now_ns() + 16000000LL;
}

static void frame_damage(void *data, struct zwlr_screencopy_frame_v1 *frame,
                         uint32_t x, uint32_t y, uint32_t width, uint32_t height) {
    (void)data; (void)frame; (void)x; (void)y; (void)width; (void)height;
}

static void frame_linux_dmabuf(void *data, struct zwlr_screencopy_frame_v1 *frame,
                               uint32_t format, uint32_t width, uint32_t height) {
    (void)data; (void)frame; (void)format; (void)width; (void)height;
}

static void frame_buffer_done(void *data, struct zwlr_screencopy_frame_v1 *frame) {
    RecorderState *s = (RecorderState *)data;
    /* every format is offered: copy once into the buffer made for the first */
    if (s->have_buffer && s->running && s->wl_buffer[s->current_buf]) {
        issue_copy(s, frame);
    } else {
        zwlr_screencopy_frame_v1_destroy(frame);
        s->pending_frame = NULL;
        s->frame_pending = false;
        s->running = false;
    }
}

static const struct zwlr_screencopy_frame_v1_listener frame_listener = {
    .buffer = frame_buffer,
    .flags = frame_flags,
    .ready = frame_ready,
    .failed = frame_failed,
    .damage = frame_damage,
    .linux_dmabuf = frame_linux_dmabuf,
    .buffer_done = frame_buffer_done,
};

static void request_frame(RecorderState *s) {
    if (!s->manager || !s->output || s->frame_pending) return;
    s->have_buffer = false;
    struct zwlr_screencopy_frame_v1 *frame = zwlr_screencopy_manager_v1_capture_output(
        s->manager, 1 /* cursor */, s->output
    );
    s->pending_frame = frame;
    s->frame_pending = true;
    zwlr_screencopy_frame_v1_add_listener(frame, &frame_listener, s);
    wl_display_flush(s->display);
}

static void registry_global(void *data, struct wl_registry *registry,
                            uint32_t name, const char *interface, uint32_t version) {
    RecorderState *s = (RecorderState *)data;
    if (strcmp(interface, wl_shm_interface.name) == 0) {
        s->shm = wl_registry_bind(registry, name, &wl_shm_interface, 1);
    } else if (strcmp(interface, wl_output_interface.name) == 0) {
        if (s->current_output_idx == s->target_output_idx && !s->output) {
            s->output = wl_registry_bind(registry, name, &wl_output_interface, 1);
        }
        s->current_output_idx++;
    } else if (strcmp(interface, zwlr_screencopy_manager_v1_interface.name) == 0) {
        s->manager_version = version < 3 ? version : 3;
        s->manager = wl_registry_bind(registry, name, &zwlr_screencopy_manager_v1_interface, s->manager_version);
    }
}

static void registry_global_remove(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data; (void)registry; (void)name;
}

static const struct wl_registry_listener registry_listener = {
    .global = registry_global,
    .global_remove = registry_global_remove,
};

static void sigint_handler(int sig) {
    (void)sig;
    state.running = false;
}

int main(int argc, char **argv) {
    prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = sigint_handler;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGINT, &sa, NULL);
    sigaction(SIGTERM, &sa, NULL);
    signal(SIGPIPE, SIG_IGN);

    memset(&state, 0, sizeof(state));
    state.shm_fd[0] = -1;
    state.shm_fd[1] = -1;
    state.last_ready = -1;
    state.pipe_fd = STDOUT_FILENO;
    state.target_fps = DEFAULT_FPS;
    state.running = true;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--info") == 0) {
            info_only = true;
        } else if (strcmp(argv[i], "--fps") == 0 && i + 1 < argc) {
            int fps = atoi(argv[++i]);
            if (fps > 0 && fps <= 360) {
                state.target_fps = fps;
            }
        } else if (strcmp(argv[i], "--output") == 0 && i + 1 < argc) {
            state.target_output_idx = atoi(argv[++i]);
            if (state.target_output_idx < 0) state.target_output_idx = 0;
        }
    }

    state.display = wl_display_connect(NULL);
    if (!state.display) {
        fprintf(stderr, "[infynitae-record] Failed to connect to Wayland display\n");
        return 1;
    }

    state.registry = wl_display_get_registry(state.display);
    wl_registry_add_listener(state.registry, &registry_listener, &state);
    wl_display_roundtrip(state.display);

    if (!state.manager || !state.shm || !state.output) {
        fprintf(stderr, "[infynitae-record] Missing required Wayland interfaces\n");
        return 1;
    }

    struct stat st;
    if (fstat(STDOUT_FILENO, &st) == 0 && S_ISFIFO(st.st_mode)) {
        /* 8.3 MB frames take 127 blocking writes each in a 64 KB pipe; 1 MB cuts that to 8. */
        fcntl(STDOUT_FILENO, F_SETPIPE_SZ, 1 << 20);
    }

    pthread_mutex_init(&state.write_mu, NULL);
    pthread_cond_init(&state.write_cv, NULL);
    if (!info_only) {
        if (pthread_create(&state.writer_thread, NULL, writer_thread_main, &state) == 0) {
            state.writer_started = true;
        } else {
            fprintf(stderr, "[infynitae-record] Failed to start writer thread\n");
            return 1;
        }
    }

    request_frame(&state);

    int64_t interval_ns = 1000000000LL / state.target_fps;
    int wl_fd = wl_display_get_fd(state.display);

    while (state.running) {
        if (wl_display_dispatch_pending(state.display) == -1) {
            break;
        }
        if (!state.running) {
            break;
        }

        int64_t now = now_ns();
        if (!state.frame_pending && state.last_ready < 0 && now >= state.retry_after_ns) {
            request_frame(&state);
        }

        if (state.last_ready >= 0) {
            if (state.next_emit_ns == 0) {
                state.next_emit_ns = now;
            }
            if (now >= state.next_emit_ns) {
                if (!write_buffer(&state, state.last_ready)) {
                    break;
                }
                now = now_ns();
                state.next_emit_ns += interval_ns;
                if (state.next_emit_ns < now - 2 * interval_ns) {
                    state.next_emit_ns = now + interval_ns;
                }
                if (!state.frame_pending && state.running && now >= state.retry_after_ns) {
                    request_frame(&state);
                }
            }
        }

        if (!state.running) {
            break;
        }

        bool reading;
        while (!(reading = wl_display_prepare_read(state.display) == 0)) {
            if (wl_display_dispatch_pending(state.display) == -1) {
                break;
            }
        }
        if (!reading) {
            break;
        }
        if (!state.running) {
            wl_display_cancel_read(state.display);
            break;
        }

        short events = POLLIN;
        if (wl_display_flush(state.display) == -1) {
            if (errno == EAGAIN) {
                events |= POLLOUT;
            } else {
                wl_display_cancel_read(state.display);
                break;
            }
        }

        int64_t wait_ns = 50000000LL;
        now = now_ns();
        if (state.last_ready >= 0) {
            int64_t rem_ns = state.next_emit_ns - now;
            wait_ns = rem_ns > 0 ? rem_ns : 0;
            if (wait_ns > 100000000LL) wait_ns = 100000000LL;
        } else if (!state.frame_pending && state.retry_after_ns > now) {
            wait_ns = state.retry_after_ns - now;
            if (wait_ns > 50000000LL) wait_ns = 50000000LL;
        }

        struct timespec ts = {
            .tv_sec = (time_t)(wait_ns / 1000000000LL),
            .tv_nsec = (long)(wait_ns % 1000000000LL),
        };
        struct pollfd pfd = { .fd = wl_fd, .events = events };
        int ret = ppoll(&pfd, 1, &ts, NULL);
        if (ret > 0 && (pfd.revents & POLLIN)) {
            if (wl_display_read_events(state.display) == -1) {
                break;
            }
        } else {
            wl_display_cancel_read(state.display);
            if (ret < 0 && errno != EINTR) {
                break;
            }
            if (ret > 0 && (pfd.revents & (POLLERR | POLLHUP))) {
                break;
            }
        }
    }

    if (state.writer_started) {
        pthread_mutex_lock(&state.write_mu);
        state.write_stop = true;
        pthread_cond_signal(&state.write_cv);
        pthread_mutex_unlock(&state.write_mu);
        pthread_join(state.writer_thread, NULL);
    }
    free(state.write_buf);
    pthread_cond_destroy(&state.write_cv);
    pthread_mutex_destroy(&state.write_mu);

    if (state.pending_frame) {
        zwlr_screencopy_frame_v1_destroy(state.pending_frame);
    }

    for (int i = 0; i < 2; i++) {
        if (state.wl_buffer[i]) wl_buffer_destroy(state.wl_buffer[i]);
        if (state.shm_data[i]) munmap(state.shm_data[i], state.shm_size[i]);
        if (state.shm_fd[i] >= 0) close(state.shm_fd[i]);
    }
    if (state.output) wl_output_destroy(state.output);
    if (state.manager) zwlr_screencopy_manager_v1_destroy(state.manager);
    if (state.shm) wl_shm_destroy(state.shm);
    if (state.registry) wl_registry_destroy(state.registry);
    if (state.display) wl_display_disconnect(state.display);

    return 0;
}
