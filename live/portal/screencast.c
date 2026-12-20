/*
 * Screen sharing for Infynitae's portal: what org.freedesktop.impl.portal.ScreenCast streams
 * (remote-desktop.c answers the calls). Before 2026-11-25 xdg-desktop-portal-wlr did this and ran
 * all session (43 MB on the owner's PC); now the portal does it itself.
 *
 * A source is picked with live/screenshare-chooser ("Monitor: DP-1" or "Window: title (app)"
 * lines). Its frames come from the compositor (ext-image-copy-capture: a screen, or one window of
 * ext-foreign-toplevel-list), straight into the buffers of a PipeWire stream: GPU buffers
 * (dmabuf, linear, the only kind the compositor offers) when the app takes them, so the
 * compositor draws into them on the GPU; shared memory otherwise, which the compositor fills
 * with a copy on its main thread. The compositor keeps private windows out and shares no
 * window while locked; it sends a frame only when something changed, and at most as often as
 * the app asked (maxFramerate).
 */

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <gbm.h>
#include <glib-unix.h>
#include <pipewire/pipewire.h>
#include <signal.h>
#include <spa/buffer/meta.h>
#include <spa/param/video/format-utils.h>
#include <spa/pod/builder.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <wayland-client.h>
#include <xf86drm.h>

#include "ext-foreign-toplevel-list-v1-protocol.h"
#include "ext-image-capture-source-v1-protocol.h"
#include "ext-image-copy-capture-v1-protocol.h"
#include "linux-dmabuf-v1-protocol.h"
#include "remote-desktop.h"
#include "screencast.h"
#include "xdg-output-protocol.h"

#define DRM_FORMAT_XRGB8888 0x34325258
#define MOD_LINEAR UINT64_C(0)
#define DEFAULT_FPS 60
#define MAX_STREAMS 16

/* ---- the compositor: screens, windows, capture -------------------------------------------- */

typedef struct {
    uint32_t name;
    struct wl_output *output;
    struct zxdg_output_v1 *xdg;
    char *connector;
    int32_t x, y, w, h; /* logical px */
} Screen;

typedef struct {
    struct ext_foreign_toplevel_handle_v1 *handle;
    char *title, *app_id;
} Window;

static struct wl_display *wl;
static struct wl_registry *wl_reg;
static guint wl_source;
static struct wl_shm *shm;
static struct zwp_linux_dmabuf_v1 *linux_dmabuf;
static struct zxdg_output_manager_v1 *xdg_outputs;
static struct ext_image_copy_capture_manager_v1 *copy_manager;
static struct ext_output_image_capture_source_manager_v1 *screen_sources;
static struct ext_foreign_toplevel_image_capture_source_manager_v1 *window_sources;
static struct ext_foreign_toplevel_list_v1 *toplevels;
static GList *screens; /* Screen* */
static GList *windows; /* Window* */
static GList *casts;   /* Cast* */

static void xdg_position(void *data, struct zxdg_output_v1 *x, int32_t px, int32_t py) {
    ((Screen *)data)->x = px;
    ((Screen *)data)->y = py;
}
static void xdg_size(void *data, struct zxdg_output_v1 *x, int32_t w, int32_t h) {
    ((Screen *)data)->w = w;
    ((Screen *)data)->h = h;
}
static void xdg_name(void *data, struct zxdg_output_v1 *x, const char *name) {
    g_free(((Screen *)data)->connector);
    ((Screen *)data)->connector = g_strdup(name);
}
static void xdg_noop(void *data, struct zxdg_output_v1 *x) {}
static void xdg_str(void *data, struct zxdg_output_v1 *x, const char *s) {}
static const struct zxdg_output_v1_listener xdg_listener = { xdg_position, xdg_size, xdg_noop, xdg_name, xdg_str };

static void screen_watch(Screen *s) {
    if (xdg_outputs && !s->xdg) {
        s->xdg = zxdg_output_manager_v1_get_xdg_output(xdg_outputs, s->output);
        zxdg_output_v1_add_listener(s->xdg, &xdg_listener, s);
    }
}

static void window_closed(void *data, struct ext_foreign_toplevel_handle_v1 *h) {
    Window *w = data;
    windows = g_list_remove(windows, w);
    ext_foreign_toplevel_handle_v1_destroy(h);
    g_free(w->title);
    g_free(w->app_id);
    g_free(w);
}
static void window_done(void *data, struct ext_foreign_toplevel_handle_v1 *h) {}
static void window_title(void *data, struct ext_foreign_toplevel_handle_v1 *h, const char *t) {
    g_free(((Window *)data)->title);
    ((Window *)data)->title = g_strdup(t);
}
static void window_app_id(void *data, struct ext_foreign_toplevel_handle_v1 *h, const char *a) {
    g_free(((Window *)data)->app_id);
    ((Window *)data)->app_id = g_strdup(a);
}
static void window_identifier(void *data, struct ext_foreign_toplevel_handle_v1 *h, const char *i) {}
static const struct ext_foreign_toplevel_handle_v1_listener window_listener = {
    window_closed, window_done, window_title, window_app_id, window_identifier,
};
static void toplevel_new(void *data, struct ext_foreign_toplevel_list_v1 *l,
                         struct ext_foreign_toplevel_handle_v1 *h) {
    Window *w = g_new0(Window, 1);
    w->handle = h;
    ext_foreign_toplevel_handle_v1_add_listener(h, &window_listener, w);
    windows = g_list_append(windows, w);
}
static void toplevels_finished(void *data, struct ext_foreign_toplevel_list_v1 *l) {}
static const struct ext_foreign_toplevel_list_v1_listener toplevels_listener = { toplevel_new, toplevels_finished };

static void registry_global(void *data, struct wl_registry *r, uint32_t name, const char *iface,
                            uint32_t version) {
    if (strcmp(iface, wl_output_interface.name) == 0) {
        Screen *s = g_new0(Screen, 1);
        s->name = name;
        s->output = wl_registry_bind(r, name, &wl_output_interface, 1);
        screens = g_list_append(screens, s);
        screen_watch(s);
    } else if (strcmp(iface, zxdg_output_manager_v1_interface.name) == 0 && version >= 2) {
        xdg_outputs = wl_registry_bind(r, name, &zxdg_output_manager_v1_interface, 2);
        for (GList *l = screens; l; l = l->next)
            screen_watch(l->data);
    } else if (strcmp(iface, wl_shm_interface.name) == 0) {
        shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
    } else if (strcmp(iface, zwp_linux_dmabuf_v1_interface.name) == 0 && version >= 3) {
        linux_dmabuf = wl_registry_bind(r, name, &zwp_linux_dmabuf_v1_interface, 3);
    } else if (strcmp(iface, ext_image_copy_capture_manager_v1_interface.name) == 0) {
        copy_manager = wl_registry_bind(r, name, &ext_image_copy_capture_manager_v1_interface, 1);
    } else if (strcmp(iface, ext_output_image_capture_source_manager_v1_interface.name) == 0) {
        screen_sources = wl_registry_bind(r, name, &ext_output_image_capture_source_manager_v1_interface, 1);
    } else if (strcmp(iface, ext_foreign_toplevel_image_capture_source_manager_v1_interface.name) == 0) {
        window_sources = wl_registry_bind(r, name, &ext_foreign_toplevel_image_capture_source_manager_v1_interface, 1);
    } else if (strcmp(iface, ext_foreign_toplevel_list_v1_interface.name) == 0) {
        toplevels = wl_registry_bind(r, name, &ext_foreign_toplevel_list_v1_interface, 1);
        ext_foreign_toplevel_list_v1_add_listener(toplevels, &toplevels_listener, NULL);
    }
}

static void registry_global_remove(void *data, struct wl_registry *r, uint32_t name) {
    for (GList *l = screens; l; l = l->next) {
        Screen *s = l->data;
        if (s->name == name) {
            if (s->xdg)
                zxdg_output_v1_destroy(s->xdg);
            wl_output_destroy(s->output);
            screens = g_list_delete_link(screens, l);
            g_free(s->connector);
            g_free(s);
            return;
        }
    }
}
static const struct wl_registry_listener registry_listener = { registry_global, registry_global_remove };

static void wl_teardown(void);

typedef struct {
    GSource base;
    struct wl_display *display;
    GPollFD pfd;
    gboolean reading;
    void (*on_disconnect)(void);
} WlSource;

static gboolean wl_source_prepare(GSource *base, gint *timeout) {
    WlSource *s = (WlSource *)base;
    *timeout = -1;
    if (!s->display)
        return TRUE;
    if (!s->reading) {
        if (wl_display_flush(s->display) < 0) {
            if (errno == EAGAIN) {
                s->pfd.events = G_IO_IN | G_IO_OUT | G_IO_HUP | G_IO_ERR;
            } else {
                return TRUE;
            }
        } else {
            s->pfd.events = G_IO_IN | G_IO_HUP | G_IO_ERR;
        }
        if (wl_display_prepare_read(s->display) < 0) {
            /* Events are already queued in libwayland's buffer; dispatch immediately. */
            return TRUE;
        }
        s->reading = TRUE;
    }
    return FALSE;
}

static gboolean wl_source_check(GSource *base) {
    WlSource *s = (WlSource *)base;
    if (s->reading) {
        if (s->pfd.revents & G_IO_IN) {
            wl_display_read_events(s->display);
        } else {
            wl_display_cancel_read(s->display);
        }
        s->reading = FALSE;
    }
    return (s->pfd.revents & (G_IO_IN | G_IO_OUT | G_IO_HUP | G_IO_ERR)) != 0;
}

static gboolean wl_source_dispatch(GSource *base, GSourceFunc cb, gpointer data) {
    (void)cb;
    (void)data;
    WlSource *s = (WlSource *)base;
    if (!s->display)
        return G_SOURCE_REMOVE;
    if (s->pfd.revents & G_IO_OUT) {
        if (wl_display_flush(s->display) < 0 && errno != EAGAIN) {
            s->display = NULL;
            if (s->on_disconnect)
                s->on_disconnect();
            return G_SOURCE_REMOVE;
        }
    }
    if ((s->pfd.revents & (G_IO_HUP | G_IO_ERR)) ||
        wl_display_dispatch_pending(s->display) < 0 ||
        wl_display_get_error(s->display) != 0) {
        s->display = NULL;
        if (s->on_disconnect)
            s->on_disconnect();
        return G_SOURCE_REMOVE;
    }
    return G_SOURCE_CONTINUE;
}

static void wl_source_finalize(GSource *base) {
    WlSource *s = (WlSource *)base;
    if (s->reading && s->display) {
        wl_display_cancel_read(s->display);
        s->reading = FALSE;
    }
}

static GSourceFuncs wl_source_funcs = {
    .prepare = wl_source_prepare,
    .check = wl_source_check,
    .dispatch = wl_source_dispatch,
    .finalize = wl_source_finalize,
};

guint portal_wl_source_add(struct wl_display *display, void (*on_disconnect)(void)) {
    int fd = display ? wl_display_get_fd(display) : -1;
    if (fd < 0)
        return 0;
    WlSource *s = (WlSource *)g_source_new(&wl_source_funcs, sizeof(WlSource));
    s->display = display;
    s->on_disconnect = on_disconnect;
    s->pfd.fd = fd;
    s->pfd.events = G_IO_IN | G_IO_HUP | G_IO_ERR;
    s->pfd.revents = 0;
    s->reading = FALSE;
    g_source_add_poll(&s->base, &s->pfd);
    guint id = g_source_attach(&s->base, NULL);
    g_source_unref(&s->base);
    return id;
}

static void wl_disconnected(void) {
    g_printerr("[infynitae-portal] screen sharing: the compositor went away; will reconnect on next share\n");
    wl_source = 0; /* returning G_SOURCE_REMOVE removes this source */
    wl_teardown();
}

/* ---- PipeWire, run by the portal's GLib loop ----------------------------------------------- */

static struct pw_loop *pw_main;
static struct pw_context *pw_ctx;
static struct pw_core *pw_core;
static struct spa_hook pw_core_listener;
static guint pw_source;
static guint pw_teardown_id;

static void cancel_all_casts(void);

static void pw_teardown(gboolean drop_loop) {
    if (pw_teardown_id) {
        g_source_remove(pw_teardown_id);
        pw_teardown_id = 0;
    }
    cancel_all_casts();
    if (pw_core) {
        spa_hook_remove(&pw_core_listener);
        pw_core_disconnect(pw_core);
        pw_core = NULL;
    }
    if (drop_loop) {
        if (pw_source) {
            g_source_remove(pw_source);
            pw_source = 0;
        }
        if (pw_ctx) {
            pw_context_destroy(pw_ctx);
            pw_ctx = NULL;
        }
        if (pw_main) {
            pw_loop_leave(pw_main);
            pw_loop_destroy(pw_main);
            pw_main = NULL;
        }
    }
}

static gboolean pw_teardown_idle(gpointer data) {
    (void)data;
    pw_teardown_id = 0;
    pw_teardown(FALSE);
    return G_SOURCE_REMOVE;
}

static void on_pw_core_error(void *data, uint32_t id, int seq, int res, const char *message) {
    (void)data;
    (void)seq;
    if (id == PW_ID_CORE || res == -EPIPE || res == -ECONNRESET || res == -ESHUTDOWN) {
        g_printerr("[infynitae-portal] screen sharing: PipeWire disconnected (%s); will reconnect on next share\n",
                   message ? message : strerror(-res));
        if (!pw_teardown_id)
            pw_teardown_id = g_idle_add(pw_teardown_idle, NULL);
    }
}

static const struct pw_core_events pw_core_events = {
    PW_VERSION_CORE_EVENTS,
    .error = on_pw_core_error,
};

static gboolean pw_readable(gint fd, GIOCondition cond, gpointer data) {
    (void)fd;
    (void)data;
    if (!pw_main || (cond & (G_IO_HUP | G_IO_ERR)) || pw_loop_iterate(pw_main, 0) < 0) {
        g_printerr("[infynitae-portal] screen sharing: PipeWire loop went away; will reconnect on next share\n");
        pw_source = 0; /* returning G_SOURCE_REMOVE removes this source */
        pw_teardown(TRUE);
        return G_SOURCE_REMOVE;
    }
    return G_SOURCE_CONTINUE;
}

/* the GPU that dmabuf frames are made on: the compositor's (dmabuf_device), opened once */
static struct gbm_device *gbm;
static dev_t gbm_dev;

static gboolean gbm_for(dev_t dev) {
    if (gbm)
        return gbm_dev == dev;
    drmDevicePtr device;
    if (drmGetDeviceFromDevId(dev, 0, &device) != 0)
        return FALSE;
    int fd = -1;
    if (device->available_nodes & (1 << DRM_NODE_RENDER))
        fd = open(device->nodes[DRM_NODE_RENDER], O_RDWR | O_CLOEXEC);
    drmFreeDevice(&device);
    if (fd < 0)
        return FALSE;
    gbm = gbm_create_device(fd);
    if (!gbm) {
        close(fd);
        return FALSE;
    }
    gbm_dev = dev;
    return TRUE;
}

/* The compositor's display when this portal was started before it (the session starts the portal
 * early, for shortcuts and settings): the name the session put in the user manager's environment
 * (systemctl --user import-environment WAYLAND_DISPLAY). */
static void load_wayland_display(gboolean force) {
    if (!force) {
        const char *wd = g_getenv("WAYLAND_DISPLAY");
        if (wd && *wd) return;
    }
    GDBusConnection *bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, NULL);
    if (!bus) return;
    GVariant *reply = g_dbus_connection_call_sync(
        bus, "org.freedesktop.systemd1", "/org/freedesktop/systemd1",
        "org.freedesktop.DBus.Properties", "Get",
        g_variant_new("(ss)", "org.freedesktop.systemd1.Manager", "Environment"),
        G_VARIANT_TYPE("(v)"), G_DBUS_CALL_FLAGS_NONE, 2000, NULL, NULL);
    g_object_unref(bus);
    if (!reply) return;
    GVariant *v = NULL;
    g_variant_get(reply, "(v)", &v);
    if (g_variant_is_of_type(v, G_VARIANT_TYPE_STRING_ARRAY)) {
        gsize n = 0;
        const gchar **env = g_variant_get_strv(v, &n);
        for (gsize i = 0; i < n; i++) {
            if (g_str_has_prefix(env[i], "WAYLAND_DISPLAY=") && env[i][16]) {
                g_setenv("WAYLAND_DISPLAY", env[i] + 16, TRUE);
                break;
            }
        }
        g_free(env);
    }
    g_variant_unref(v);
    g_variant_unref(reply);
}

void learn_wayland_display(void) {
    load_wayland_display(FALSE);
}

void refresh_wayland_display(void) {
    load_wayland_display(TRUE);
}

void ensure_wayland_display(void) {
    const char *wd = g_getenv("WAYLAND_DISPLAY");
    if (!wd || !*wd) {
        refresh_wayland_display();
        return;
    }
    struct wl_display *d = wl_display_connect(NULL);
    if (d) {
        wl_display_disconnect(d);
        return;
    }
    refresh_wayland_display();
}

struct wl_display *portal_wl_connect(void) {
    learn_wayland_display();
    struct wl_display *d = wl_display_connect(NULL);
    if (!d) {
        /* After a compositor restart, WAYLAND_DISPLAY may have changed (e.g. wayland-1 -> wayland-2). */
        refresh_wayland_display();
        d = wl_display_connect(NULL);
    }
    return d;
}

/* Connected on demand (and reconnected after a compositor restart): FALSE when something needed is missing. */
static gboolean ready(void) {
    if (wl && wl_display_get_error(wl) != 0)
        wl_teardown();
    if (!wl) {
        wl = portal_wl_connect();
        if (!wl) {
            g_printerr("[infynitae-portal] screen sharing: no Wayland display\n");
            return FALSE;
        }
        wl_reg = wl_display_get_registry(wl);
        wl_registry_add_listener(wl_reg, &registry_listener, NULL);
        if (wl_display_roundtrip(wl) < 0 || wl_display_roundtrip(wl) < 0) {
            g_printerr("[infynitae-portal] screen sharing: compositor disconnected during setup\n");
            wl_teardown();
            return FALSE;
        }
        wl_source = portal_wl_source_add(wl, wl_disconnected);
    }
    if (!copy_manager || !screen_sources || !shm) {
        g_printerr("[infynitae-portal] screen sharing: the compositor does not let this portal "
                   "capture (ALLOW_CAPTURE)\n");
        wl_teardown();
        return FALSE;
    }
    if (!pw_ctx) {
        static gboolean pw_inited = FALSE;
        if (!pw_inited) {
            pw_init(NULL, NULL);
            pw_inited = TRUE;
        }
        pw_main = pw_loop_new(NULL);
        if (!pw_main) {
            g_printerr("[infynitae-portal] screen sharing: could not create PipeWire loop\n");
            return FALSE;
        }
        pw_loop_enter(pw_main);
        pw_ctx = pw_context_new(pw_main, NULL, 0);
        if (!pw_ctx) {
            pw_loop_leave(pw_main);
            pw_loop_destroy(pw_main);
            pw_main = NULL;
            g_printerr("[infynitae-portal] screen sharing: could not create PipeWire context\n");
            return FALSE;
        }
        pw_source = g_unix_fd_add(pw_loop_get_fd(pw_main), G_IO_IN | G_IO_HUP | G_IO_ERR,
                                  pw_readable, NULL);
    }
    if (!pw_core) {
        pw_core = pw_ctx ? pw_context_connect(pw_ctx, NULL, 0) : NULL;
        if (!pw_core) {
            g_printerr("[infynitae-portal] screen sharing: PipeWire is not running: %s\n", strerror(errno));
            return FALSE;
        }
        spa_zero(pw_core_listener);
        pw_core_add_listener(pw_core, &pw_core_listener, &pw_core_events, NULL);
    }
    return TRUE;
}

/* ---- a stream: one source's frames ------------------------------------------------------- */

typedef struct {
    struct wl_buffer *wl;
    struct gbm_bo *bo;
} Buffer;

typedef struct {
    Cast *cast;
    guint32 kind; /* CAST_MONITOR or CAST_WINDOW */
    struct wl_output *output; /* for CAST_MONITOR deduplication */
    struct ext_foreign_toplevel_handle_v1 *toplevel; /* for CAST_WINDOW deduplication */
    char *connector; /* for CAST_MONITOR output matching */
    int32_t x, y, lw, lh; /* a screen's place and logical size */
    struct ext_image_capture_source_v1 *source;
    struct ext_image_copy_capture_session_v1 *session;
    /* the constraints the compositor sent last: size, shm XRGB8888, linear dmabuf */
    uint32_t w, h;
    gboolean shm_ok, dmabuf_ok;
    dev_t dev;
    gboolean known; /* a first `done` came */
    struct pw_stream *stream;
    struct spa_hook listener;
    uint32_t node;
    gboolean dmabuf; /* what the app took */
    uint32_t fps;
    gboolean streaming;
    struct ext_image_copy_capture_frame_v1 *frame;
    struct pw_buffer *buffer;  /* being filled, or kept after a failed frame */
    struct pw_buffer *filled;  /* waiting for the next graph cycle */
    uint64_t pts, seq;
    gint64 last_us;
    guint timer;
} Stream;

typedef struct {
    Cast *cast;
    GSubprocess *proc;
    GCancellable *cancellable;
} ChooseOp;

struct Cast {
    guint32 types, cursor;
    gboolean multiple;
    GPtrArray *streams; /* Stream* */
    CastStarted started;
    CastEnded ended;
    gpointer data;
    ChooseOp *choosing;
    guint ending;
};

static void capture_next(Stream *s);

static gboolean capture_later(gpointer data) {
    Stream *s = data;
    s->timer = 0;
    capture_next(s);
    return G_SOURCE_REMOVE;
}

static void capture_in(Stream *s, gint64 us) {
    if (!s->timer)
        s->timer = g_timeout_add(MAX(1, us / 1000), capture_later, s);
}

static void frame_transform(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t t) {}
static void frame_damage(void *d, struct ext_image_copy_capture_frame_v1 *f, int32_t x, int32_t y, int32_t w, int32_t h) {}
static void frame_time(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t hi, uint32_t lo, uint32_t ns) {
    ((Stream *)d)->pts = (((uint64_t)hi << 32 | lo) * SPA_NSEC_PER_SEC) + ns;
}

static void frame_ready(void *d, struct ext_image_copy_capture_frame_v1 *f) {
    Stream *s = d;
    ext_image_copy_capture_frame_v1_destroy(f);
    s->frame = NULL;
    struct spa_buffer *b = s->buffer->buffer;
    b->datas[0].chunk->size = b->datas[0].maxsize;
    struct spa_meta_header *h = spa_buffer_find_meta_data(b, SPA_META_Header, sizeof(*h));
    if (h) {
        h->pts = s->pts;
        h->flags = 0;
        h->seq = s->seq++;
        h->dts_offset = 0;
    }
    s->last_us = g_get_monotonic_time();
    if (pw_stream_is_driving(s->stream)) {
        /* queued in the cycle this starts (process) */
        s->filled = s->buffer;
        s->buffer = NULL;
        pw_stream_trigger_process(s->stream);
    } else {
        pw_stream_queue_buffer(s->stream, s->buffer);
        s->buffer = NULL;
        capture_next(s);
    }
}

static void frame_failed(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t reason) {
    Stream *s = d;
    ext_image_copy_capture_frame_v1_destroy(f);
    s->frame = NULL;
    /* the buffer is kept for the next frame. On new constraints (a resize) the session sends
     * them and `done`, and the next frame follows the app's new format (stream_param); a private
     * window or a locked session fails until that changes: tried again at the stream's rate */
    if (reason == EXT_IMAGE_COPY_CAPTURE_FRAME_V1_FAILURE_REASON_UNKNOWN)
        capture_in(s, G_USEC_PER_SEC / s->fps);
}
static const struct ext_image_copy_capture_frame_v1_listener frame_listener = {
    frame_transform, frame_damage, frame_time, frame_ready, frame_failed,
};

/* The next frame into a free buffer, when the app wants frames and not sooner than its rate. */
static void capture_next(Stream *s) {
    if (!s->streaming || s->frame || s->timer)
        return;
    gint64 wait = s->last_us + G_USEC_PER_SEC / s->fps - g_get_monotonic_time();
    if (wait > 0) {
        capture_in(s, wait);
        return;
    }
    if (!s->buffer)
        s->buffer = pw_stream_dequeue_buffer(s->stream);
    if (!s->buffer) {
        /* all buffers are with the app: one comes back by the next frame's time */
        capture_in(s, G_USEC_PER_SEC / s->fps);
        return;
    }
    Buffer *buf = s->buffer->user_data;
    s->frame = ext_image_copy_capture_session_v1_create_frame(s->session);
    ext_image_copy_capture_frame_v1_add_listener(s->frame, &frame_listener, s);
    ext_image_copy_capture_frame_v1_attach_buffer(s->frame, buf->wl);
    ext_image_copy_capture_frame_v1_damage_buffer(s->frame, 0, 0, s->w, s->h);
    ext_image_copy_capture_frame_v1_capture(s->frame);
    wl_display_flush(wl);
}

/* The formats offered: linear dmabuf first when the compositor and this GPU can, then shm. */
static uint32_t formats(Stream *s, struct spa_pod_builder *b, const struct spa_pod **params) {
    uint32_t n = 0;
    gboolean dmabuf = s->dmabuf_ok && linux_dmabuf && gbm_for(s->dev);
    for (int pass = dmabuf ? 0 : 1; pass < 2; pass++) {
        if (pass == 1 && !s->shm_ok)
            break;
        struct spa_pod_frame f;
        spa_pod_builder_push_object(b, &f, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat);
        spa_pod_builder_add(b, SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video),
                            SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw),
                            SPA_FORMAT_VIDEO_format, SPA_POD_Id(SPA_VIDEO_FORMAT_BGRx), 0);
        if (pass == 0) {
            spa_pod_builder_prop(b, SPA_FORMAT_VIDEO_modifier, SPA_POD_PROP_FLAG_MANDATORY);
            spa_pod_builder_long(b, MOD_LINEAR);
        }
        spa_pod_builder_add(b, SPA_FORMAT_VIDEO_size, SPA_POD_Rectangle(&SPA_RECTANGLE(s->w, s->h)),
                            SPA_FORMAT_VIDEO_framerate, SPA_POD_Fraction(&SPA_FRACTION(0, 1)),
                            SPA_FORMAT_VIDEO_maxFramerate,
                            SPA_POD_CHOICE_RANGE_Fraction(&SPA_FRACTION(DEFAULT_FPS, 1), &SPA_FRACTION(1, 1),
                                                          &SPA_FRACTION(1000, 1)),
                            0);
        params[n++] = spa_pod_builder_pop(b, &f);
    }
    return n;
}

static void stream_state(void *data, enum pw_stream_state old, enum pw_stream_state state, const char *error);
static void stream_param(void *data, uint32_t id, const struct spa_pod *param);
static void stream_add_buffer(void *data, struct pw_buffer *b);
static void stream_remove_buffer(void *data, struct pw_buffer *b);
static void stream_process(void *data);
static const struct pw_stream_events stream_events = {
    PW_VERSION_STREAM_EVENTS,
    .state_changed = stream_state,
    .param_changed = stream_param,
    .add_buffer = stream_add_buffer,
    .remove_buffer = stream_remove_buffer,
    .process = stream_process,
};

static void cast_report(Cast *c);
static void stream_fail(Stream *s);

static void stream_connect(Stream *s) {
    uint8_t pod[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(pod, sizeof(pod));
    const struct spa_pod *params[2];
    uint32_t n = formats(s, &b, params);
    if (n == 0) {
        stream_fail(s);
        return;
    }
    s->stream = pw_stream_new(pw_core, "infynitae-screencast",
                              pw_properties_new(PW_KEY_MEDIA_CLASS, "Video/Source", NULL));
    if (!s->stream) {
        stream_fail(s);
        return;
    }
    pw_stream_add_listener(s->stream, &s->listener, &stream_events, s);
    s->node = SPA_ID_INVALID;
    pw_stream_connect(s->stream, PW_DIRECTION_OUTPUT, PW_ID_ANY,
                      PW_STREAM_FLAG_DRIVER | PW_STREAM_FLAG_ALLOC_BUFFERS, params, n);
}

static void stream_state(void *data, enum pw_stream_state old, enum pw_stream_state state, const char *error) {
    Stream *s = data;
    if (state == PW_STREAM_STATE_ERROR) {
        g_printerr("[infynitae-portal] screen sharing: stream: %s\n", error ? error : "error");
        stream_fail(s);
        return;
    }
    s->streaming = state == PW_STREAM_STATE_STREAMING;
    if (s->node == SPA_ID_INVALID && pw_stream_get_node_id(s->stream) != SPA_ID_INVALID) {
        s->node = pw_stream_get_node_id(s->stream);
        cast_report(s->cast);
    }
    if (s->streaming)
        capture_next(s);
}

/* The app picked a format: buffers for it (allocated here: add_buffer). */
static void stream_param(void *data, uint32_t id, const struct spa_pod *param) {
    Stream *s = data;
    if (id != SPA_PARAM_Format || !param)
        return;
    struct spa_video_info_raw info;
    if (spa_format_video_raw_parse(param, &info) < 0)
        return;
    s->dmabuf = spa_pod_find_prop(param, NULL, SPA_FORMAT_VIDEO_modifier) != NULL;
    s->fps = info.max_framerate.denom && info.max_framerate.num
                 ? MAX(1, info.max_framerate.num / info.max_framerate.denom)
                 : DEFAULT_FPS;
    uint8_t pod[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(pod, sizeof(pod));
    const struct spa_pod *params[2];
    params[0] = spa_pod_builder_add_object(
        &b, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(4, 2, 8),
        SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(1),
        SPA_PARAM_BUFFERS_dataType, SPA_POD_CHOICE_FLAGS_Int(1 << (s->dmabuf ? SPA_DATA_DmaBuf : SPA_DATA_MemFd)));
    params[1] = spa_pod_builder_add_object(
        &b, SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
        SPA_PARAM_META_type, SPA_POD_Id(SPA_META_Header),
        SPA_PARAM_META_size, SPA_POD_Int(sizeof(struct spa_meta_header)));
    pw_stream_update_params(s->stream, params, 2);
    /* after a resize nothing else asks for the first frame into the new buffers */
    capture_in(s, 0);
}

static void stream_add_buffer(void *data, struct pw_buffer *pb) {
    Stream *s = data;
    struct spa_data *d = &pb->buffer->datas[0];
    Buffer *buf = g_new0(Buffer, 1);
    uint32_t stride, offset = 0;
    int fd;
    if (s->dmabuf) {
        uint64_t mod = MOD_LINEAR;
        buf->bo = gbm_bo_create_with_modifiers2(gbm, s->w, s->h, DRM_FORMAT_XRGB8888, &mod, 1, GBM_BO_USE_RENDERING);
        fd = buf->bo ? gbm_bo_get_fd(buf->bo) : -1;
        if (fd < 0) {
            if (buf->bo)
                gbm_bo_destroy(buf->bo);
            g_free(buf);
            pw_stream_set_error(s->stream, -ENOMEM, "no GPU buffer");
            return;
        }
        stride = gbm_bo_get_stride(buf->bo);
        offset = gbm_bo_get_offset(buf->bo, 0);
        struct zwp_linux_buffer_params_v1 *p = zwp_linux_dmabuf_v1_create_params(linux_dmabuf);
        zwp_linux_buffer_params_v1_add(p, fd, 0, offset, stride, MOD_LINEAR >> 32, MOD_LINEAR & 0xffffffff);
        buf->wl = zwp_linux_buffer_params_v1_create_immed(p, s->w, s->h, DRM_FORMAT_XRGB8888, 0);
        zwp_linux_buffer_params_v1_destroy(p);
        d->type = SPA_DATA_DmaBuf;
    } else {
        if (s->w == 0 || s->h == 0 || (uint64_t)s->w * 4 * s->h > (uint64_t)INT32_MAX) {
            g_free(buf);
            pw_stream_set_error(s->stream, -EINVAL, "invalid frame size");
            return;
        }
        stride = s->w * 4;
        fd = memfd_create("infynitae-screencast", MFD_CLOEXEC);
        if (fd < 0 || ftruncate(fd, (off_t)stride * s->h) < 0) {
            if (fd >= 0)
                close(fd);
            g_free(buf);
            pw_stream_set_error(s->stream, -errno, "no memory for a frame");
            return;
        }
        struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, (int32_t)(stride * s->h));
        buf->wl = pool ? wl_shm_pool_create_buffer(pool, 0, s->w, s->h, stride, WL_SHM_FORMAT_XRGB8888) : NULL;
        if (pool)
            wl_shm_pool_destroy(pool);
        if (!buf->wl) {
            close(fd);
            g_free(buf);
            pw_stream_set_error(s->stream, -ENOMEM, "no shm buffer");
            return;
        }
        d->type = SPA_DATA_MemFd;
    }
    d->fd = fd;
    d->flags = SPA_DATA_FLAG_READWRITE;
    d->mapoffset = 0;
    d->maxsize = stride * s->h;
    d->data = NULL;
    d->chunk->offset = offset;
    d->chunk->stride = stride;
    d->chunk->size = 0;
    pb->user_data = buf;
}

static void stream_remove_buffer(void *data, struct pw_buffer *pb) {
    Stream *s = data;
    Buffer *buf = pb->user_data;
    if (!buf)
        return;
    if (s->buffer == pb) {
        if (s->frame) {
            ext_image_copy_capture_frame_v1_destroy(s->frame);
            s->frame = NULL;
        }
        s->buffer = NULL;
    }
    if (s->filled == pb)
        s->filled = NULL;
    wl_buffer_destroy(buf->wl);
    if (buf->bo)
        gbm_bo_destroy(buf->bo);
    close(pb->buffer->datas[0].fd);
    pb->buffer->datas[0].fd = -1;
    pb->user_data = NULL;
    g_free(buf);
}

static void stream_process(void *data) {
    Stream *s = data;
    if (s->filled) {
        pw_stream_queue_buffer(s->stream, s->filled);
        s->filled = NULL;
    }
    capture_next(s);
}

/* ---- the capture session's constraints ------------------------------------------------- */

static void session_size(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t w, uint32_t h) {
    Stream *s = d;
    s->w = w;
    s->h = h;
    s->shm_ok = s->dmabuf_ok = FALSE;
}
static void session_shm(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t format) {
    if (format == WL_SHM_FORMAT_XRGB8888)
        ((Stream *)d)->shm_ok = TRUE;
}
static void session_device(void *d, struct ext_image_copy_capture_session_v1 *x, struct wl_array *dev) {
    if (dev->size == sizeof(dev_t))
        memcpy(&((Stream *)d)->dev, dev->data, sizeof(dev_t));
}
static void session_dmabuf(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t format, struct wl_array *mods) {
    uint64_t *mod;
    if (format == DRM_FORMAT_XRGB8888)
        wl_array_for_each(mod, mods) if (*mod == MOD_LINEAR) ((Stream *)d)->dmabuf_ok = TRUE;
}

/* The constraints are complete: the first time the stream is made, after a resize the app is
 * offered the new size (it picks a format again, and new buffers follow). */
static void session_done(void *d, struct ext_image_copy_capture_session_v1 *x) {
    Stream *s = d;
    if (!s->known) {
        s->known = TRUE;
        stream_connect(s);
        return;
    }
    if (!s->stream)
        return;
    uint8_t pod[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(pod, sizeof(pod));
    const struct spa_pod *params[2];
    pw_stream_update_params(s->stream, params, formats(s, &b, params));
}

static gboolean cast_end(gpointer data) {
    Cast *c = data;
    c->ending = 0;
    if (c->ended)
        c->ended(c->data);
    return G_SOURCE_REMOVE;
}

/* A stream that cannot start fails its Start (node 0); one that ran ends the cast. */
static void stream_fail(Stream *s) {
    Cast *c = s->cast;
    if (c->started) {
        s->node = 0;
        cast_report(c);
    } else if (!c->ending) {
        /* from the main loop: `ended` frees the cast, this stream with it */
        c->ending = g_idle_add(cast_end, c);
    }
}

static void session_stopped(void *d, struct ext_image_copy_capture_session_v1 *x) {
    stream_fail(d);
}
static const struct ext_image_copy_capture_session_v1_listener session_listener = {
    session_size, session_shm, session_device, session_dmabuf, session_done, session_stopped,
};

/* ---- a cast ---------------------------------------------------------------------------- */

Cast *cast_new(void) {
    if (!ready())
        return NULL;
    Cast *c = g_new0(Cast, 1);
    c->types = CAST_MONITOR;
    c->cursor = CURSOR_HIDDEN;
    c->streams = g_ptr_array_new();
    casts = g_list_append(casts, c);
    return c;
}

void cast_select(Cast *c, GVariant *options) {
    guint32 v;
    gboolean multiple = FALSE;
    if (g_variant_lookup(options, "types", "u", &v) && (v & (CAST_MONITOR | CAST_WINDOW)))
        c->types = v & (CAST_MONITOR | CAST_WINDOW);
    if (g_variant_lookup(options, "cursor_mode", "u", &v) && (v & (CURSOR_HIDDEN | CURSOR_EMBEDDED)))
        c->cursor = v;
    c->multiple = g_variant_lookup(options, "multiple", "b", &multiple) && multiple;
}

const char *cast_stream_connector(const Cast *c, guint32 node) {
    if (!c || !c->streams)
        return NULL;
    for (guint i = 0; i < c->streams->len; i++) {
        Stream *s = g_ptr_array_index(c->streams, i);
        if (s->kind == CAST_MONITOR && s->node == node)
            return s->connector;
    }
    return NULL;
}

static void stream_free(Stream *s) {
    if (s->timer)
        g_source_remove(s->timer);
    if (s->frame)
        ext_image_copy_capture_frame_v1_destroy(s->frame);
    s->frame = NULL;
    if (s->stream)
        pw_stream_destroy(s->stream); /* its buffers go (remove_buffer) */
    if (s->session)
        ext_image_copy_capture_session_v1_destroy(s->session);
    if (s->source)
        ext_image_capture_source_v1_destroy(s->source);
    if (wl)
        wl_display_flush(wl);
    g_free(s->connector);
    g_free(s);
}

/* Tears down half-started streams from the main loop after a startup failure, so pw_stream_destroy
 * is not called synchronously inside a PipeWire state_changed callback. */
static gboolean cast_cleanup_streams(gpointer data) {
    Cast *c = data;
    c->ending = 0;
    for (guint i = 0; i < c->streams->len; i++)
        stream_free(g_ptr_array_index(c->streams, i));
    g_ptr_array_set_size(c->streams, 0);
    return G_SOURCE_REMOVE;
}

/* Start's answer once every stream has its PipeWire node (or any failed: node 0). */
static void cast_report(Cast *c) {
    if (!c->started || c->streams->len == 0)
        return;
    for (guint i = 0; i < c->streams->len; i++) {
        Stream *s = g_ptr_array_index(c->streams, i);
        if (s->node == 0) {
            CastStarted started = c->started;
            c->started = NULL;
            if (!c->ending && c->streams->len > 0)
                c->ending = g_idle_add(cast_cleanup_streams, c);
            started(NULL, c->data);
            return;
        }
    }
    GVariantBuilder streams;
    g_variant_builder_init(&streams, G_VARIANT_TYPE("a(ua{sv})"));
    for (guint i = 0; i < c->streams->len; i++) {
        Stream *s = g_ptr_array_index(c->streams, i);
        if (s->node == SPA_ID_INVALID) {
            g_variant_builder_clear(&streams);
            return;
        }
        GVariantBuilder props;
        g_variant_builder_init(&props, G_VARIANT_TYPE_VARDICT);
        g_variant_builder_add(&props, "{sv}", "source_type", g_variant_new_uint32(s->kind));
        if (s->kind == CAST_MONITOR) {
            g_variant_builder_add(&props, "{sv}", "position", g_variant_new("(ii)", s->x, s->y));
            g_variant_builder_add(&props, "{sv}", "size", g_variant_new("(ii)", s->lw, s->lh));
        } else {
            g_variant_builder_add(&props, "{sv}", "size", g_variant_new("(ii)", (gint32)s->w, (gint32)s->h));
        }
        g_variant_builder_add(&streams, "(ua{sv})", s->node, &props);
    }
    CastStarted started = c->started;
    c->started = NULL;
    started(g_variant_builder_end(&streams), c->data);
}

static Stream *stream_add(Cast *c, guint32 kind, struct ext_image_capture_source_v1 *source) {
    if (!source)
        return NULL;
    struct ext_image_copy_capture_session_v1 *session = ext_image_copy_capture_manager_v1_create_session(
        copy_manager, source,
        c->cursor == CURSOR_EMBEDDED ? EXT_IMAGE_COPY_CAPTURE_MANAGER_V1_OPTIONS_PAINT_CURSORS : 0);
    if (!session) {
        ext_image_capture_source_v1_destroy(source);
        return NULL;
    }
    Stream *s = g_new0(Stream, 1);
    s->cast = c;
    s->kind = kind;
    s->fps = DEFAULT_FPS;
    s->node = SPA_ID_INVALID;
    s->source = source;
    s->session = session;
    ext_image_copy_capture_session_v1_add_listener(s->session, &session_listener, s);
    g_ptr_array_add(c->streams, s);
    if (wl)
        wl_display_flush(wl);
    return s;
}

/* the chooser's line for a window: one line, as the chooser shows it */
static char *window_line(Window *w) {
    char *line = g_strdup_printf("Window: %s (%s)", w->title ? w->title : "", w->app_id ? w->app_id : "");
    g_strdelimit(line, "\n\r", ' ');
    return line;
}

static gboolean cast_has_output(const Cast *c, struct wl_output *output) {
    for (guint i = 0; i < c->streams->len; i++) {
        Stream *s = g_ptr_array_index(c->streams, i);
        if (s->kind == CAST_MONITOR && s->output == output)
            return TRUE;
    }
    return FALSE;
}

static gboolean cast_has_toplevel(const Cast *c, struct ext_foreign_toplevel_handle_v1 *handle) {
    for (guint i = 0; i < c->streams->len; i++) {
        Stream *s = g_ptr_array_index(c->streams, i);
        if (s->kind == CAST_WINDOW && s->toplevel == handle)
            return TRUE;
    }
    return FALSE;
}

/* Parses chooser stdout lines ("Monitor: <name>" or "Window: <title> (<app>)") and opens one
 * capture stream per unique selection, capped at 1 (single-select) or MAX_STREAMS (multiple). */
static void cast_apply_choices(Cast *c, const char *out) {
    if (!out || !*out)
        return;
    guint limit = c->multiple ? MAX_STREAMS : 1;
    char **lines = g_strsplit(out, "\n", -1);
    for (char **it = lines; *it && c->streams->len < limit; it++) {
        char *line = g_strstrip(*it);
        if (!*line)
            continue;
        if (g_str_has_prefix(line, "Monitor: ") && (c->types & CAST_MONITOR) && screen_sources) {
            const char *connector = line + 9;
            for (GList *l = screens; l; l = l->next) {
                Screen *sc = l->data;
                if (g_strcmp0(sc->connector, connector) == 0) {
                    if (cast_has_output(c, sc->output))
                        break;
                    Stream *s = stream_add(c, CAST_MONITOR,
                                           ext_output_image_capture_source_manager_v1_create_source(
                                               screen_sources, sc->output));
                    if (s) {
                        s->output = sc->output;
                        s->connector = g_strdup(sc->connector);
                        s->x = sc->x;
                        s->y = sc->y;
                        s->lw = sc->w;
                        s->lh = sc->h;
                    }
                    break;
                }
            }
        } else if (g_str_has_prefix(line, "Window: ") && (c->types & CAST_WINDOW) && window_sources) {
            for (GList *l = windows; l; l = l->next) {
                Window *w = l->data;
                char *wline = window_line(w);
                gboolean match = g_strcmp0(wline, line) == 0;
                g_free(wline);
                if (match) {
                    if (cast_has_toplevel(c, w->handle))
                        break;
                    Stream *s = stream_add(c, CAST_WINDOW,
                                           ext_foreign_toplevel_image_capture_source_manager_v1_create_source(
                                               window_sources, w->handle));
                    if (s)
                        s->toplevel = w->handle;
                    break;
                }
            }
        }
    }
    g_strfreev(lines);
}

static void chosen(GObject *source, GAsyncResult *res, gpointer data) {
    ChooseOp *op = data;
    char *out = NULL;
    GError *error = NULL;
    gboolean ok = g_subprocess_communicate_utf8_finish(G_SUBPROCESS(source), res, &out, NULL, &error);
    Cast *c = op->cast;
    if (c && c->choosing == op)
        c->choosing = NULL;
    g_object_unref(op->proc);
    g_object_unref(op->cancellable);
    g_free(op);
    if (!c) {
        g_free(out);
        g_clear_error(&error);
        return; /* the cast is gone or Start was closed */
    }
    if (!ok) {
        if (!g_error_matches(error, G_IO_ERROR, G_IO_ERROR_CANCELLED))
            g_printerr("[infynitae-portal] screen sharing: the chooser failed: %s\n", error->message);
        g_error_free(error);
    }
    cast_apply_choices(c, out);
    g_free(out);
    if (c->streams->len == 0 && c->started) {
        CastStarted started = c->started;
        c->started = NULL;
        started(NULL, c->data);
    }
}

void cast_start(Cast *c, CastStarted started, CastEnded ended, gpointer data) {
    cast_cancel(c);
    if (!wl || wl_display_roundtrip(wl) < 0) {
        wl_teardown();
        if (!ready() || wl_display_roundtrip(wl) < 0) {
            g_printerr("[infynitae-portal] screen sharing: cannot reach compositor\n");
            started(NULL, data);
            return;
        }
    }
    /* A wl_output learned during the roundtrip above binds zxdg_output_v1 asynchronously; one more
     * roundtrip delivers its connector name before building the chooser list. */
    for (GList *l = screens; l; l = l->next) {
        if (!((Screen *)l->data)->connector) {
            if (wl_display_roundtrip(wl) < 0) {
                wl_teardown();
                started(NULL, data);
                return;
            }
            break;
        }
    }
    c->started = started;
    c->ended = ended;
    c->data = data;
    GString *lines = g_string_new(NULL);
    if (c->types & CAST_MONITOR)
        for (GList *l = screens; l; l = l->next)
            if (((Screen *)l->data)->connector)
                g_string_append_printf(lines, "Monitor: %s\n", ((Screen *)l->data)->connector);
    if ((c->types & CAST_WINDOW) && window_sources)
        for (GList *l = windows; l; l = l->next) {
            char *line = window_line(l->data);
            g_string_append_printf(lines, "%s\n", line);
            g_free(line);
        }
    char *checkout = checkout_dir();
    char *chooser = g_build_filename(checkout, "live", "screenshare-chooser", NULL);
    g_free(checkout);
    GError *error = NULL;
    GSubprocessLauncher *launcher = g_subprocess_launcher_new(
        G_SUBPROCESS_FLAGS_STDIN_PIPE | G_SUBPROCESS_FLAGS_STDOUT_PIPE);
    if (c->multiple)
        g_subprocess_launcher_setenv(launcher, "INFYNITAE_CHOOSER_MULTIPLE", "1", TRUE);
    else
        g_subprocess_launcher_unsetenv(launcher, "INFYNITAE_CHOOSER_MULTIPLE");
    GSubprocess *p = g_subprocess_launcher_spawn(launcher, &error, chooser, NULL);
    g_object_unref(launcher);
    g_free(chooser);
    if (!p) {
        g_printerr("[infynitae-portal] screen sharing: no chooser: %s\n", error->message);
        g_error_free(error);
        g_string_free(lines, TRUE);
        c->started = NULL;
        started(NULL, data);
        return;
    }
    ChooseOp *op = g_new0(ChooseOp, 1);
    op->cast = c;
    op->proc = p;
    op->cancellable = g_cancellable_new();
    c->choosing = op;
    g_subprocess_communicate_utf8_async(p, lines->str, op->cancellable, chosen, op);
    g_string_free(lines, TRUE);
}

void cast_cancel(Cast *c) {
    if (c->ending) {
        g_source_remove(c->ending);
        c->ending = 0;
    }
    if (c->choosing) {
        ChooseOp *op = c->choosing;
        c->choosing = NULL;
        op->cast = NULL;
        g_subprocess_send_signal(op->proc, SIGTERM);
        g_cancellable_cancel(op->cancellable);
    }
    c->started = NULL;
    c->ended = NULL;
    for (guint i = 0; i < c->streams->len; i++)
        stream_free(g_ptr_array_index(c->streams, i));
    g_ptr_array_set_size(c->streams, 0);
}

void cast_free(Cast *c) {
    casts = g_list_remove(casts, c);
    cast_cancel(c);
    g_ptr_array_unref(c->streams);
    g_free(c);
}

static void cancel_all_casts(void) {
    GList *snapshot = g_list_copy(casts);
    for (GList *l = snapshot; l; l = l->next) {
        Cast *c = l->data;
        if (!g_list_find(casts, c))
            continue;
        CastStarted started = c->started;
        CastEnded ended = c->ended;
        gpointer data = c->data;
        gboolean had_streams = c->streams->len > 0;
        cast_cancel(c);
        if (started)
            started(NULL, data);
        else if (had_streams && ended)
            ended(data);
    }
    g_list_free(snapshot);
}

static void wl_teardown(void) {
    if (wl_source) {
        g_source_remove(wl_source);
        wl_source = 0;
    }
    /* Cancel active/pending casts while Wayland proxies can still be freed before disconnect. */
    cancel_all_casts();
    for (GList *l = screens; l; l = l->next) {
        Screen *s = l->data;
        if (s->xdg)
            zxdg_output_v1_destroy(s->xdg);
        if (s->output)
            wl_output_destroy(s->output);
        g_free(s->connector);
        g_free(s);
    }
    g_list_free(screens);
    screens = NULL;
    for (GList *l = windows; l; l = l->next) {
        Window *w = l->data;
        if (w->handle)
            ext_foreign_toplevel_handle_v1_destroy(w->handle);
        g_free(w->title);
        g_free(w->app_id);
        g_free(w);
    }
    g_list_free(windows);
    windows = NULL;
    if (toplevels) {
        ext_foreign_toplevel_list_v1_destroy(toplevels);
        toplevels = NULL;
    }
    if (window_sources) {
        ext_foreign_toplevel_image_capture_source_manager_v1_destroy(window_sources);
        window_sources = NULL;
    }
    if (screen_sources) {
        ext_output_image_capture_source_manager_v1_destroy(screen_sources);
        screen_sources = NULL;
    }
    if (copy_manager) {
        ext_image_copy_capture_manager_v1_destroy(copy_manager);
        copy_manager = NULL;
    }
    if (xdg_outputs) {
        zxdg_output_manager_v1_destroy(xdg_outputs);
        xdg_outputs = NULL;
    }
    if (linux_dmabuf) {
        zwp_linux_dmabuf_v1_destroy(linux_dmabuf);
        linux_dmabuf = NULL;
    }
    if (shm) {
        wl_shm_destroy(shm);
        shm = NULL;
    }
    if (wl_reg) {
        wl_registry_destroy(wl_reg);
        wl_reg = NULL;
    }
    if (wl) {
        wl_display_disconnect(wl);
        wl = NULL;
    }
}
