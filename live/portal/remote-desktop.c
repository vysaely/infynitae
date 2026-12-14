/*
 * Remote desktop for Infynitae's portal: org.freedesktop.impl.portal.RemoteDesktop, and
 * org.freedesktop.impl.portal.ScreenCast for screen sharing and a remote desktop's screens.
 *
 * ScreenCast's sources and PipeWire streams are screencast.c's (xdg-desktop-portal-wlr's before
 * 2026-11-25). A screen share's Start asks you first (live/remote/screenshare-ask: this time,
 * always, or deny; owner, 2026-10-31). A remote desktop session adds the input. The first time
 * an app asks you are asked (live/remote/remote-desktop-ask); then its pointer drives a virtual
 * pointer (zwlr_virtual_pointer_v1; one per shared screen for absolute motion, bound to it) and
 * its keys a virtual keyboard that uploads the keymap the compositor gave this client, so the
 * compositor takes it as a real keyboard: the shortcuts work, and while locked it types nothing
 * (owner, 2026-10-25). "Always" is remembered only for an app with a sandbox app id
 * (~/.local/state/infynitae/screenshare-allowed, remote-desktop-allowed; one id per line, delete
 * a line to be asked again). Only xdg-desktop-portal may call this backend. env.sh routes
 * ScreenCast here always, RemoteDesktop when REMOTE_DESKTOP is on.
 */

#define _GNU_SOURCE
#include <errno.h>
#include <gio/gio.h>
#include <glib-unix.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <wayland-client.h>
#include <xkbcommon/xkbcommon-keysyms.h>
#include <xkbcommon/xkbcommon-names.h>
#include <xkbcommon/xkbcommon.h>

#include "remote-desktop.h"
#include "screencast.h"
#include "virtual-keyboard-protocol.h"
#include "wlr-virtual-pointer-protocol.h"
#include "xdg-output-protocol.h"

#define OBJECT_PATH "/org/freedesktop/portal/desktop"
#define RD_IFACE "org.freedesktop.impl.portal.RemoteDesktop"
#define SC_IFACE "org.freedesktop.impl.portal.ScreenCast"
#define SESSION_IFACE "org.freedesktop.impl.portal.Session"
#define REQUEST_IFACE "org.freedesktop.impl.portal.Request"

#define DEVICE_KEYBOARD 1
#define DEVICE_POINTER 2

static const gchar rd_xml[] =
  "<node>"
  "  <interface name='org.freedesktop.impl.portal.RemoteDesktop'>"
  "    <property name='AvailableDeviceTypes' type='u' access='read'/>"
  "    <property name='version' type='u' access='read'/>"
  "    <method name='CreateSession'>"
  "      <arg type='o' name='handle' direction='in'/>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='s' name='app_id' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='u' name='response' direction='out'/>"
  "      <arg type='a{sv}' name='results' direction='out'/>"
  "    </method>"
  "    <method name='SelectDevices'>"
  "      <arg type='o' name='handle' direction='in'/>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='s' name='app_id' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='u' name='response' direction='out'/>"
  "      <arg type='a{sv}' name='results' direction='out'/>"
  "    </method>"
  "    <method name='Start'>"
  "      <arg type='o' name='handle' direction='in'/>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='s' name='app_id' direction='in'/>"
  "      <arg type='s' name='parent_window' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='u' name='response' direction='out'/>"
  "      <arg type='a{sv}' name='results' direction='out'/>"
  "    </method>"
  "    <method name='NotifyPointerMotion'>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='d' name='dx' direction='in'/>"
  "      <arg type='d' name='dy' direction='in'/>"
  "    </method>"
  "    <method name='NotifyPointerMotionAbsolute'>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='u' name='stream' direction='in'/>"
  "      <arg type='d' name='x' direction='in'/>"
  "      <arg type='d' name='y' direction='in'/>"
  "    </method>"
  "    <method name='NotifyPointerButton'>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='i' name='button' direction='in'/>"
  "      <arg type='u' name='state' direction='in'/>"
  "    </method>"
  "    <method name='NotifyPointerAxis'>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='d' name='dx' direction='in'/>"
  "      <arg type='d' name='dy' direction='in'/>"
  "    </method>"
  "    <method name='NotifyPointerAxisDiscrete'>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='u' name='axis' direction='in'/>"
  "      <arg type='i' name='steps' direction='in'/>"
  "    </method>"
  "    <method name='NotifyKeyboardKeycode'>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='i' name='keycode' direction='in'/>"
  "      <arg type='u' name='state' direction='in'/>"
  "    </method>"
  "    <method name='NotifyKeyboardKeysym'>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='i' name='keysym' direction='in'/>"
  "      <arg type='u' name='state' direction='in'/>"
  "    </method>"
  "  </interface>"
  "  <interface name='org.freedesktop.impl.portal.ScreenCast'>"
  "    <property name='AvailableSourceTypes' type='u' access='read'/>"
  "    <property name='AvailableCursorModes' type='u' access='read'/>"
  "    <property name='version' type='u' access='read'/>"
  "    <method name='CreateSession'>"
  "      <arg type='o' name='handle' direction='in'/>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='s' name='app_id' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='u' name='response' direction='out'/>"
  "      <arg type='a{sv}' name='results' direction='out'/>"
  "    </method>"
  "    <method name='SelectSources'>"
  "      <arg type='o' name='handle' direction='in'/>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='s' name='app_id' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='u' name='response' direction='out'/>"
  "      <arg type='a{sv}' name='results' direction='out'/>"
  "    </method>"
  "    <method name='Start'>"
  "      <arg type='o' name='handle' direction='in'/>"
  "      <arg type='o' name='session_handle' direction='in'/>"
  "      <arg type='s' name='app_id' direction='in'/>"
  "      <arg type='s' name='parent_window' direction='in'/>"
  "      <arg type='a{sv}' name='options' direction='in'/>"
  "      <arg type='u' name='response' direction='out'/>"
  "      <arg type='a{sv}' name='results' direction='out'/>"
  "    </method>"
  "  </interface>"
  "  <interface name='org.freedesktop.impl.portal.Session'>"
  "    <property name='version' type='u' access='read'/>"
  "    <method name='Close'/>"
  "    <signal name='Closed'/>"
  "  </interface>"
  "  <interface name='org.freedesktop.impl.portal.Request'>"
  "    <method name='Close'/>"
  "  </interface>"
  "</node>";

/* ---- the compositor: outputs, the seat's keymap, the virtual devices --------------------- */

typedef struct {
    uint32_t name;
    struct wl_output *output;
    struct zxdg_output_v1 *xdg;
    char *connector;
    int32_t x, y, w, h;
} Output;

static struct wl_display *wl;
static struct wl_registry *wl_reg;
static guint wl_source;
static struct wl_seat *seat;
static struct wl_keyboard *seat_keyboard;
static struct zwlr_virtual_pointer_manager_v1 *vp_manager;
static struct zwp_virtual_keyboard_manager_v1 *vk_manager;
static struct zxdg_output_manager_v1 *xdg_output_manager;
static GList *outputs; /* Output* */
static char *keymap_text;
static uint32_t keymap_size;
static struct xkb_context *xkb_ctx;
static struct xkb_keymap *xkb_keymap;
static struct {
    uint32_t depressed;
    uint32_t latched;
    uint32_t locked;
    xkb_layout_index_t group;
} seat_mods;

static void sessions_upload_keymap(void);

static void xdg_output_position(void *data, struct zxdg_output_v1 *x, int32_t px, int32_t py) {
    Output *o = data;
    o->x = px;
    o->y = py;
}
static void xdg_output_size(void *data, struct zxdg_output_v1 *x, int32_t w, int32_t h) {
    Output *o = data;
    o->w = w;
    o->h = h;
}
static void xdg_output_name(void *data, struct zxdg_output_v1 *x, const char *name) {
    (void)x;
    Output *o = data;
    g_free(o->connector);
    o->connector = g_strdup(name);
}
static void xdg_output_noop(void *data, struct zxdg_output_v1 *x) {}
static void xdg_output_str(void *data, struct zxdg_output_v1 *x, const char *s) {}
static const struct zxdg_output_v1_listener xdg_output_listener = {
    xdg_output_position, xdg_output_size, xdg_output_noop, xdg_output_name, xdg_output_str,
};

static void output_watch(Output *o) {
    if (xdg_output_manager && o->output && !o->xdg) {
        o->xdg = zxdg_output_manager_v1_get_xdg_output(xdg_output_manager, o->output);
        zxdg_output_v1_add_listener(o->xdg, &xdg_output_listener, o);
    }
}

static int keymap_memfd(void) {
    if (!keymap_text || keymap_size == 0)
        return -1;
    int fd = memfd_create("infynitae-keymap", MFD_CLOEXEC);
    if (fd < 0)
        return -1;
    size_t written = 0;
    while (written < keymap_size) {
        ssize_t n = write(fd, keymap_text + written, keymap_size - written);
        if (n < 0) {
            if (errno == EINTR)
                continue;
            close(fd);
            return -1;
        }
        written += (size_t)n;
    }
    return fd;
}

static gboolean keymap_upload(struct zwp_virtual_keyboard_v1 *keyboard) {
    if (!keyboard)
        return FALSE;
    int fd = keymap_memfd();
    if (fd < 0)
        return FALSE;
    zwp_virtual_keyboard_v1_keymap(keyboard, WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1, fd, keymap_size);
    close(fd);
    return TRUE;
}

/* the seat's keymap, as the compositor sends it: every active virtual keyboard uploads it back */
static void kb_keymap(void *data, struct wl_keyboard *k, uint32_t format, int32_t fd, uint32_t size) {
    (void)data;
    (void)k;
    if (format == WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1 && size > 0) {
        char *map = mmap(NULL, size, PROT_READ, MAP_PRIVATE, fd, 0);
        if (map != MAP_FAILED) {
            g_free(keymap_text);
            keymap_text = g_malloc(size + 1);
            memcpy(keymap_text, map, size);
            keymap_text[size] = '\0';
            keymap_size = size;
            munmap(map, size);
            if (!xkb_ctx)
                xkb_ctx = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
            if (xkb_keymap)
                xkb_keymap_unref(xkb_keymap);
            xkb_keymap = xkb_ctx
                ? xkb_keymap_new_from_string(xkb_ctx, keymap_text, XKB_KEYMAP_FORMAT_TEXT_V1,
                                             XKB_KEYMAP_COMPILE_NO_FLAGS)
                : NULL;
            if (!xkb_keymap || seat_mods.group >= xkb_keymap_num_layouts(xkb_keymap))
                seat_mods.group = 0;
            sessions_upload_keymap();
        }
    }
    close(fd);
}
static void kb_enter(void *d, struct wl_keyboard *k, uint32_t s, struct wl_surface *f, struct wl_array *a) {}
static void kb_leave(void *d, struct wl_keyboard *k, uint32_t s, struct wl_surface *f) {}
static void kb_key(void *d, struct wl_keyboard *k, uint32_t s, uint32_t t, uint32_t key, uint32_t st) {}
static void kb_modifiers(void *data, struct wl_keyboard *k, uint32_t serial,
                         uint32_t depressed, uint32_t latched, uint32_t locked, uint32_t group) {
    (void)data;
    (void)k;
    (void)serial;
    seat_mods.depressed = depressed;
    seat_mods.latched = latched;
    seat_mods.locked = locked;
    if (xkb_keymap) {
        xkb_layout_index_t n = xkb_keymap_num_layouts(xkb_keymap);
        seat_mods.group = (n > 0 && group < n) ? group : 0;
    } else {
        seat_mods.group = group;
    }
}
static void kb_repeat(void *d, struct wl_keyboard *k, int32_t r, int32_t delay) {}
static const struct wl_keyboard_listener kb_listener = {
    kb_keymap, kb_enter, kb_leave, kb_key, kb_modifiers, kb_repeat,
};

static void registry_global(void *data, struct wl_registry *r, uint32_t name, const char *iface,
                            uint32_t version) {
    if (strcmp(iface, wl_seat_interface.name) == 0 && !seat) {
        seat = wl_registry_bind(r, name, &wl_seat_interface, 1);
        seat_keyboard = wl_seat_get_keyboard(seat);
        wl_keyboard_add_listener(seat_keyboard, &kb_listener, NULL);
    } else if (strcmp(iface, wl_output_interface.name) == 0) {
        Output *o = g_new0(Output, 1);
        o->name = name;
        o->output = wl_registry_bind(r, name, &wl_output_interface, 1);
        outputs = g_list_append(outputs, o);
        output_watch(o);
    } else if (strcmp(iface, zwlr_virtual_pointer_manager_v1_interface.name) == 0 && version >= 2) {
        vp_manager = wl_registry_bind(r, name, &zwlr_virtual_pointer_manager_v1_interface, 2);
    } else if (strcmp(iface, zwp_virtual_keyboard_manager_v1_interface.name) == 0) {
        vk_manager = wl_registry_bind(r, name, &zwp_virtual_keyboard_manager_v1_interface, 1);
    } else if (strcmp(iface, zxdg_output_manager_v1_interface.name) == 0 && version >= 2) {
        xdg_output_manager = wl_registry_bind(r, name, &zxdg_output_manager_v1_interface, 2);
        for (GList *l = outputs; l; l = l->next)
            output_watch(l->data);
    }
}

static void registry_global_remove(void *data, struct wl_registry *r, uint32_t name) {
    for (GList *l = outputs; l; l = l->next) {
        Output *o = l->data;
        if (o->name == name) {
            if (o->xdg)
                zxdg_output_v1_destroy(o->xdg);
            wl_output_destroy(o->output);
            outputs = g_list_delete_link(outputs, l);
            g_free(o->connector);
            g_free(o);
            return;
        }
    }
}

static const struct wl_registry_listener registry_listener = {
    registry_global, registry_global_remove,
};

static void wl_teardown(void);

static gboolean wl_readable(gint fd, GIOCondition cond, gpointer data) {
    (void)fd;
    (void)data;
    if (!wl || (cond & (G_IO_HUP | G_IO_ERR)) || wl_display_dispatch(wl) < 0) {
        g_printerr("[infynitae-portal] remote desktop: the compositor went away; will reconnect on next session\n");
        wl_source = 0; /* returning G_SOURCE_REMOVE removes this source */
        wl_teardown();
        return G_SOURCE_REMOVE;
    }
    return G_SOURCE_CONTINUE;
}

/* The compositor, connected on demand (and reconnected after a compositor restart):
 * everything the virtual devices need, or FALSE. */
static gboolean wl_ready(void) {
    if (wl && (wl_display_get_error(wl) != 0 || wl_display_roundtrip(wl) < 0))
        wl_teardown();
    if (wl)
        return vp_manager && vk_manager && seat && keymap_text;
    wl = portal_wl_connect();
    if (!wl) {
        g_printerr("[infynitae-portal] remote desktop: no Wayland display\n");
        return FALSE;
    }
    xkb_ctx = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
    wl_reg = wl_display_get_registry(wl);
    wl_registry_add_listener(wl_reg, &registry_listener, NULL);
    if (wl_display_roundtrip(wl) < 0 || wl_display_roundtrip(wl) < 0) {
        g_printerr("[infynitae-portal] remote desktop: compositor disconnected during setup\n");
        wl_teardown();
        return FALSE;
    }
    wl_source = g_unix_fd_add(wl_display_get_fd(wl), G_IO_IN | G_IO_HUP | G_IO_ERR,
                              wl_readable, NULL);
    if (!vp_manager || !vk_manager || !seat || !keymap_text)
        g_printerr("[infynitae-portal] remote desktop: the compositor lacks virtual input\n");
    return vp_manager && vk_manager && seat && keymap_text;
}

static uint32_t now_ms(void) {
    return (uint32_t)(g_get_monotonic_time() / 1000);
}

/* ---- sessions --------------------------------------------------------------------------- */

typedef struct {
    uint32_t node;
    guint32 source_type; /* CAST_MONITOR or CAST_WINDOW */
    gboolean has_position;
    int32_t x, y, w, h; /* where the stream's screen is, logical px */
    char *connector;    /* xdg_output name from screencast.c, for wl_output identity matching */
    struct zwlr_virtual_pointer_v1 *pointer; /* bound to that screen, for absolute motion */
} Stream;

static void stream_clear(gpointer data) {
    Stream *st = data;
    g_clear_pointer(&st->connector, g_free);
}

#define KEY_LEFTSHIFT 42
#define KEY_RIGHTSHIFT 54
#define KEY_RIGHTALT 100
#define SHIFT_LEFT_BIT 1u
#define SHIFT_RIGHT_BIT 2u
#define MAX_ACTIVE_KEYSYMS 32

typedef struct {
    uint32_t keysym;
    uint32_t keycode;
    gboolean need_shift;
    gboolean need_level3;
    gboolean is_mod_key;
} ActiveKeysym;

typedef struct {
    char *handle;
    char *app_id;
    gboolean remote;  /* a RemoteDesktop session (else a ScreenCast one) */
    Cast *cast;       /* its screens, once it has sources */
    struct Call *starting; /* the Start waiting for the chooser and the streams */
    gboolean started;
    guint32 devices;
    guint reg_id;
    GArray *streams; /* Stream */
    struct zwlr_virtual_pointer_v1 *pointer;
    struct zwp_virtual_keyboard_v1 *keyboard;
    /* Modifier ownership: remote-pressed vs portal-synthesized Shift and Level3/AltGr. */
    guint8 client_shift_mask;
    gboolean synth_shift_down;
    uint32_t client_level3_keys[4];
    guint client_level3_count;
    gboolean synth_level3_down;
    uint32_t synth_level3_key;
    ActiveKeysym active_keysyms[MAX_ACTIVE_KEYSYMS];
    guint active_keysym_count;
} Session;

static GDBusConnection *conn;
static GDBusNodeInfo *node;
static GList *rd_sessions; /* Session* */

static void sessions_upload_keymap(void) {
    gboolean sent = FALSE;
    for (GList *l = rd_sessions; l; l = l->next) {
        Session *s = l->data;
        if (s->keyboard && keymap_upload(s->keyboard))
            sent = TRUE;
    }
    if (sent && wl)
        wl_display_flush(wl);
}

static void release_synth_modifiers(Session *s) {
    if (s->keyboard) {
        guint32 t = now_ms();
        if (s->synth_shift_down)
            zwp_virtual_keyboard_v1_key(s->keyboard, t, KEY_LEFTSHIFT, 0);
        if (s->synth_level3_down)
            zwp_virtual_keyboard_v1_key(s->keyboard, t, s->synth_level3_key, 0);
    }
    s->synth_shift_down = FALSE;
    s->synth_level3_down = FALSE;
    s->synth_level3_key = 0;
    s->client_shift_mask = 0;
    s->client_level3_count = 0;
    s->active_keysym_count = 0;
}

static Session *session_find(const char *handle) {
    for (GList *l = rd_sessions; l; l = l->next)
        if (g_strcmp0(((Session *)l->data)->handle, handle) == 0)
            return l->data;
    return NULL;
}

static void devices_destroy(Session *s) {
    for (guint i = 0; s->streams && i < s->streams->len; i++) {
        Stream *st = &g_array_index(s->streams, Stream, i);
        if (st->pointer)
            zwlr_virtual_pointer_v1_destroy(st->pointer);
        st->pointer = NULL;
    }
    if (s->pointer)
        zwlr_virtual_pointer_v1_destroy(s->pointer);
    release_synth_modifiers(s);
    if (s->keyboard)
        zwp_virtual_keyboard_v1_destroy(s->keyboard);
    s->pointer = NULL;
    s->keyboard = NULL;
    if (wl)
        wl_display_flush(wl);
}

static void call_cancel(Session *s, struct Call *call);

/* The session ends: its devices go (the compositor releases what they held), the cast with it. */
static void session_end(Session *s, gboolean emit_closed) {
    devices_destroy(s);
    if (s->starting)
        call_cancel(s, s->starting);
    if (s->cast) {
        cast_free(s->cast);
        s->cast = NULL;
    }
    if (emit_closed)
        g_dbus_connection_emit_signal(conn, NULL, s->handle, SESSION_IFACE, "Closed", NULL, NULL);
    if (s->reg_id)
        g_dbus_connection_unregister_object(conn, s->reg_id);
    rd_sessions = g_list_remove(rd_sessions, s);
    if (s->streams)
        g_array_unref(s->streams);
    g_free(s->handle);
    g_free(s->app_id);
    g_free(s);
}

static void wl_teardown(void) {
    if (wl_source) {
        g_source_remove(wl_source);
        wl_source = 0;
    }
    /* End active sessions while their virtual devices can still be destroyed before disconnect. */
    while (rd_sessions)
        session_end(rd_sessions->data, TRUE);
    for (GList *l = outputs; l; l = l->next) {
        Output *o = l->data;
        if (o->xdg)
            zxdg_output_v1_destroy(o->xdg);
        if (o->output)
            wl_output_destroy(o->output);
        g_free(o->connector);
        g_free(o);
    }
    g_list_free(outputs);
    outputs = NULL;
    if (seat_keyboard) {
        wl_keyboard_destroy(seat_keyboard);
        seat_keyboard = NULL;
    }
    if (seat) {
        wl_seat_destroy(seat);
        seat = NULL;
    }
    if (vp_manager) {
        zwlr_virtual_pointer_manager_v1_destroy(vp_manager);
        vp_manager = NULL;
    }
    if (vk_manager) {
        zwp_virtual_keyboard_manager_v1_destroy(vk_manager);
        vk_manager = NULL;
    }
    if (xdg_output_manager) {
        zxdg_output_manager_v1_destroy(xdg_output_manager);
        xdg_output_manager = NULL;
    }
    if (wl_reg) {
        wl_registry_destroy(wl_reg);
        wl_reg = NULL;
    }
    g_clear_pointer(&keymap_text, g_free);
    keymap_size = 0;
    if (xkb_keymap) {
        xkb_keymap_unref(xkb_keymap);
        xkb_keymap = NULL;
    }
    if (xkb_ctx) {
        xkb_context_unref(xkb_ctx);
        xkb_ctx = NULL;
    }
    memset(&seat_mods, 0, sizeof(seat_mods));
    if (wl) {
        wl_display_disconnect(wl);
        wl = NULL;
    }
}

static void method_call(GDBusConnection *c, const gchar *sender, const gchar *path,
                        const gchar *iface, const gchar *method, GVariant *params,
                        GDBusMethodInvocation *inv, gpointer data);
static GVariant *get_property(GDBusConnection *c, const gchar *sender, const gchar *path,
                              const gchar *iface, const gchar *prop, GError **error, gpointer data);
static const GDBusInterfaceVTable vtable = { method_call, get_property, NULL, { 0 } };

static Session *session_new(const char *handle, const char *app_id, gboolean remote) {
    Session *s = g_new0(Session, 1);
    s->handle = g_strdup(handle);
    s->app_id = g_strdup(app_id);
    s->remote = remote;
    s->streams = g_array_new(FALSE, TRUE, sizeof(Stream));
    g_array_set_clear_func(s->streams, stream_clear);
    s->reg_id = g_dbus_connection_register_object(
        conn, handle, g_dbus_node_info_lookup_interface(node, SESSION_IFACE), &vtable, NULL, NULL, NULL);
    rd_sessions = g_list_append(rd_sessions, s);
    return s;
}

/* ---- a call waiting for you --------------------------------------------------------------- */

/* what an app is asked for: the keyboard and mouse (remote desktop), or the screen (sharing) */
typedef enum { CONSENT_INPUT, CONSENT_SCREEN } Consent;

typedef struct Call {
    int refcount;
    GDBusMethodInvocation *inv;
    Consent consent;
    char *handle;
    guint req_reg_id;
    char *session;
    char *app_id;
    GSubprocess *proc;
    GCancellable *cancellable;
    gboolean closed;
} Call;

static Call *call_ref(Call *call) {
    call->refcount++;
    return call;
}

static void call_unref(Call *call) {
    if (!call || --call->refcount > 0)
        return;
    if (call->req_reg_id && conn) {
        g_dbus_connection_unregister_object(conn, call->req_reg_id);
        call->req_reg_id = 0;
    }
    g_clear_object(&call->proc);
    g_clear_object(&call->cancellable);
    g_free(call->handle);
    g_free(call->session);
    g_free(call->app_id);
    g_free(call);
}

static void reply(GDBusMethodInvocation *inv, guint32 response, GVariantBuilder *results) {
    GVariantBuilder empty;
    if (!results) {
        g_variant_builder_init(&empty, G_VARIANT_TYPE_VARDICT);
        results = &empty;
    }
    g_dbus_method_invocation_return_value(inv, g_variant_new("(ua{sv})", response, results));
}

/* Finishes a pending Start call once: unregisters its Request handle, sends the D-Bus reply,
 * and drops the session's ownership reference. */
static void call_complete(Call *call, guint32 response, GVariantBuilder *results) {
    if (call->closed)
        return;
    call->closed = TRUE;
    if (call->req_reg_id && conn) {
        g_dbus_connection_unregister_object(conn, call->req_reg_id);
        call->req_reg_id = 0;
    }
    GDBusMethodInvocation *inv = call->inv;
    call->inv = NULL;
    if (inv)
        reply(inv, response, results);
    Session *s = session_find(call->session);
    if (s && s->starting == call) {
        s->starting = NULL;
        call_unref(call);
    }
}

/* Aborts a pending Start (from Request.Close or Session.Close): stops any open consent dialog
 * or chooser, tears down half-started streams, and replies 2. */
static void call_cancel(Session *s, Call *call) {
    if (!call || call->closed)
        return;
    call_ref(call);
    if (call->proc)
        g_subprocess_send_signal(call->proc, SIGTERM);
    if (call->cancellable)
        g_cancellable_cancel(call->cancellable);
    if (s && s->cast)
        cast_cancel(s->cast);
    call_complete(call, 2, NULL);
    call_unref(call);
}

static Session *session_find_by_request(const char *handle) {
    for (GList *l = rd_sessions; l; l = l->next) {
        Session *s = l->data;
        if (s->starting && s->starting->req_reg_id && g_strcmp0(s->starting->handle, handle) == 0)
            return s;
    }
    return NULL;
}

/* Only monitor streams map to a wl_output: match by xdg_output connector identity first so
 * overlapping or moved outputs stay distinct, falling back to (x, y) when names are absent. */
static Output *output_for_stream(const Stream *st) {
    if (st->source_type != CAST_MONITOR)
        return NULL;
    if (st->connector && *st->connector) {
        gboolean any_named = FALSE;
        for (GList *l = outputs; l; l = l->next) {
            Output *o = l->data;
            if (o->connector && *o->connector) {
                any_named = TRUE;
                if (g_strcmp0(o->connector, st->connector) == 0)
                    return o;
            }
        }
        if (any_named)
            return NULL;
    }
    if (!st->has_position)
        return NULL;
    for (GList *l = outputs; l; l = l->next) {
        Output *o = l->data;
        if (o->x == st->x && o->y == st->y)
            return o;
    }
    return NULL;
}

/* the devices of a started remote desktop session: a pointer, one per stream, a keyboard */
static gboolean devices_create(Session *s) {
    if (!wl_ready())
        return FALSE;
    if (s->devices & DEVICE_POINTER) {
        s->pointer = zwlr_virtual_pointer_manager_v1_create_virtual_pointer(vp_manager, seat);
        for (guint i = 0; i < s->streams->len; i++) {
            Stream *st = &g_array_index(s->streams, Stream, i);
            Output *o = output_for_stream(st);
            if (o)
                st->pointer = zwlr_virtual_pointer_manager_v1_create_virtual_pointer_with_output(
                    vp_manager, seat, o->output);
        }
    }
    if (s->devices & DEVICE_KEYBOARD) {
        int fd = keymap_memfd();
        if (fd < 0)
            return FALSE;
        s->keyboard = zwp_virtual_keyboard_manager_v1_create_virtual_keyboard(vk_manager, seat);
        if (!s->keyboard) {
            close(fd);
            return FALSE;
        }
        zwp_virtual_keyboard_v1_keymap(s->keyboard, WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1, fd, keymap_size);
        close(fd);
    }
    wl_display_flush(wl);
    return TRUE;
}

/* the streams started (a(ua{sv})): kept for absolute motion, and handed on */
static void keep_streams(Session *s, GVariant *streams, GVariantBuilder *out) {
    GVariantIter it;
    guint32 node_id;
    GVariant *props;
    g_variant_iter_init(&it, streams);
    while (g_variant_iter_next(&it, "(u@a{sv})", &node_id, &props)) {
        Stream st = { .node = node_id };
        g_variant_lookup(props, "source_type", "u", &st.source_type);
        st.has_position = g_variant_lookup(props, "position", "(ii)", &st.x, &st.y);
        g_variant_lookup(props, "size", "(ii)", &st.w, &st.h);
        if (s->cast && st.source_type == CAST_MONITOR) {
            const char *connector = cast_stream_connector(s->cast, node_id);
            if (connector)
                st.connector = g_strdup(connector);
        }
        g_array_append_val(s->streams, st);
        g_variant_unref(props);
    }
    if (out)
        g_variant_builder_add(out, "{sv}", "streams", streams);
}

static void rd_finish_start(Call *call, GVariant *streams) {
    /* If the compositor disconnected, wl_ready() calls wl_teardown() which ends every active
     * session (calling call_cancel on s->starting and freeing both s and call). Handle that
     * before touching s or call further. */
    if (!wl || wl_display_get_error(wl) != 0) {
        Session *pre = session_find(call->session);
        gboolean owns_call = (pre && pre->starting == call);
        gboolean had_wl = (wl != NULL);
        if (!wl_ready()) {
            if (!(had_wl && owns_call))
                call_complete(call, 2, NULL);
            return;
        }
        if (had_wl && owns_call)
            return;
    }
    Session *s = session_find(call->session);
    if (!s || call->closed) {
        call_complete(call, 2, NULL);
        return;
    }
    GVariantBuilder results;
    g_variant_builder_init(&results, G_VARIANT_TYPE_VARDICT);
    if (streams)
        keep_streams(s, streams, &results);
    if (!devices_create(s)) {
        devices_destroy(s);
        g_array_set_size(s->streams, 0);
        if (s->cast)
            cast_cancel(s->cast);
        g_variant_builder_clear(&results);
        call_complete(call, 2, NULL);
        return;
    }
    s->started = TRUE;
    g_variant_builder_add(&results, "{sv}", "devices", g_variant_new_uint32(s->devices));
    printf("[infynitae-portal] Remote desktop started: app='%s', devices %u, streams %u\n",
           s->app_id, s->devices, s->streams->len);
    fflush(stdout);
    call_complete(call, 0, &results);
}

/* ---- asking you ------------------------------------------------------------------------- */

static char *allowed_file(Consent kind) {
    return g_build_filename(g_get_user_state_dir(), "infynitae",
                            kind == CONSENT_SCREEN ? "screenshare-allowed" : "remote-desktop-allowed",
                            NULL);
}

/* An answer is remembered only for an app with an id from its sandbox (owner, 2026-10-31): apps
 * outside a sandbox reach the portal with no id, so one remembered "always" would cover every
 * one of them; they are asked each time. */
static gboolean rememberable(const char *app_id) {
    return app_id && *app_id;
}

static gboolean always_allowed(Consent kind, const char *app_id) {
    if (!rememberable(app_id))
        return FALSE;
    char *path = allowed_file(kind), *text = NULL;
    gboolean yes = FALSE;
    if (g_file_get_contents(path, &text, NULL, NULL)) {
        char **lines = g_strsplit(text, "\n", -1);
        for (char **l = lines; *l && !yes; l++)
            yes = g_strcmp0(g_strstrip(*l), app_id) == 0;
        g_strfreev(lines);
    }
    g_free(text);
    g_free(path);
    return yes;
}

static void remember(Consent kind, const char *app_id) {
    /* one line per app: an id with a newline could add another */
    if (!rememberable(app_id) || strchr(app_id, '\n'))
        return;
    char *path = allowed_file(kind), *dir = g_path_get_dirname(path);
    g_mkdir_with_parents(dir, 0700);
    FILE *f = fopen(path, "a");
    if (f) {
        fprintf(f, "%s\n", app_id);
        fclose(f);
    }
    g_free(dir);
    g_free(path);
}

/* the chooser picked a source and its stream runs, or nothing was picked (`streams` NULL) */
static void cast_started(GVariant *streams, gpointer data) {
    Session *s = data;
    Call *call = s->starting;
    if (!call || call->closed) {
        if (streams) {
            g_variant_ref_sink(streams);
            g_variant_unref(streams);
        }
        return;
    }
    if (!streams) {
        call_complete(call, 2, NULL);
        return;
    }
    g_variant_ref_sink(streams);
    if (call->consent == CONSENT_INPUT) {
        rd_finish_start(call, streams);
    } else {
        s->started = TRUE;
        GVariantBuilder results;
        g_variant_builder_init(&results, G_VARIANT_TYPE_VARDICT);
        g_variant_builder_add(&results, "{sv}", "streams", streams);
        printf("[infynitae-portal] Screen sharing started: app='%s'\n", s->app_id);
        fflush(stdout);
        call_complete(call, 0, &results);
    }
    g_variant_unref(streams);
}

/* the compositor ended the share: the app hears that its session closed */
static void cast_ended(gpointer data) {
    session_end(data, TRUE);
}

/* After you said yes: the session's screens (the chooser), a remote desktop's input after. */
static void start_after_consent(Call *call) {
    Session *s = session_find(call->session);
    if (s && s->cast) {
        cast_start(s->cast, cast_started, cast_ended, s);
    } else if (s && call->consent == CONSENT_INPUT) {
        rd_finish_start(call, NULL);
    } else {
        call_complete(call, 2, NULL);
    }
}

static void asked(GObject *source, GAsyncResult *res, gpointer data) {
    Call *call = data;
    GSubprocess *proc = G_SUBPROCESS(source);
    char *out = NULL;
    GError *error = NULL;
    g_subprocess_communicate_utf8_finish(proc, res, &out, NULL, &error);
    g_clear_error(&error);
    if (call->proc == proc)
        g_clear_object(&call->proc);
    g_clear_object(&call->cancellable);
    if (call->closed || !call->inv) {
        g_free(out);
        call_unref(call);
        return;
    }
    char *answer = g_strstrip(out ? out : g_strdup(""));
    if (g_strcmp0(answer, "always") == 0)
        remember(call->consent, call->app_id);
    if (g_strcmp0(answer, "always") == 0 || g_strcmp0(answer, "once") == 0) {
        start_after_consent(call);
    } else {
        printf("[infynitae-portal] %s denied: app='%s'\n",
               call->consent == CONSENT_SCREEN ? "Screen sharing" : "Remote desktop", call->app_id);
        fflush(stdout);
        call_complete(call, 1, NULL);
    }
    g_free(answer);
    call_unref(call);
}

/* The checkout the session scripts run from, as they resolve it: the one install.sh recorded in
 * ~/.config/infynitae/checkout (its first line), else ~/infynitae. */
char *checkout_dir(void) {
    char *record = g_build_filename(g_get_home_dir(), ".config", "infynitae", "checkout", NULL);
    char *dir = NULL;
    if (g_file_get_contents(record, &dir, NULL, NULL)) {
        dir[strcspn(dir, "\r\n")] = '\0';
        if (!*dir)
            g_clear_pointer(&dir, g_free);
    }
    g_free(record);
    return dir ? dir : g_build_filename(g_get_home_dir(), "infynitae", NULL);
}

static void ask(Call *call) {
    ensure_wayland_display();
    char *checkout = checkout_dir();
    char *script = g_build_filename(checkout, "live", "remote",
                                    call->consent == CONSENT_SCREEN ? "screenshare-ask"
                                                                    : "remote-desktop-ask",
                                    NULL);
    g_free(checkout);
    GError *error = NULL;
    /* the app id as an argument after "--": never an option, never shell text */
    GSubprocess *p = g_subprocess_new(G_SUBPROCESS_FLAGS_STDOUT_PIPE, &error, script, "--",
                                      call->app_id, NULL);
    g_free(script);
    if (!p) {
        g_printerr("[infynitae-portal] remote desktop: cannot ask: %s\n", error->message);
        g_clear_error(&error);
        call_complete(call, 2, NULL);
        return;
    }
    call->proc = p;
    call->cancellable = g_cancellable_new();
    g_subprocess_communicate_utf8_async(p, NULL, call->cancellable, asked, call_ref(call));
}

/* ---- input ------------------------------------------------------------------------------ */

static xkb_layout_index_t active_layout_group(void) {
    if (!xkb_keymap)
        return 0;
    xkb_layout_index_t n = xkb_keymap_num_layouts(xkb_keymap);
    return (n > 0 && seat_mods.group < n) ? seat_mods.group : 0;
}

static gboolean key_has_sym_level0(struct xkb_keymap *map, xkb_keycode_t kc,
                                   xkb_layout_index_t group, xkb_keysym_t target) {
    const xkb_keysym_t *syms = NULL;
    int n = xkb_keymap_key_get_syms_by_level(map, kc, group, 0, &syms);
    for (int i = 0; i < n; i++) {
        if (syms[i] == target)
            return TRUE;
    }
    return FALSE;
}

static gboolean find_level3_sym(struct xkb_keymap *map, xkb_layout_index_t group,
                                xkb_keysym_t target, uint32_t *out_key) {
    xkb_keycode_t min = xkb_keymap_min_keycode(map);
    xkb_keycode_t max = xkb_keymap_max_keycode(map);
    xkb_keycode_t ralt = xkb_keymap_key_by_name(map, "RALT");
    xkb_keycode_t lvl3_fake = xkb_keymap_key_by_name(map, "LVL3");
    xkb_keycode_t mdsw_fake = xkb_keymap_key_by_name(map, "MDSW");

    if (ralt == XKB_KEYCODE_INVALID && (xkb_keycode_t)(KEY_RIGHTALT + 8) >= min &&
        (xkb_keycode_t)(KEY_RIGHTALT + 8) <= max)
        ralt = KEY_RIGHTALT + 8;

    /* Prefer RALT when it maps to Level3 in the active group, then any other physical key,
     * and only fall back to the virtual <LVL3>/<MDSW> keys if no physical key maps to it. */
    if (ralt != XKB_KEYCODE_INVALID && ralt >= 8 && key_has_sym_level0(map, ralt, group, target)) {
        *out_key = ralt - 8;
        return TRUE;
    }
    for (xkb_keycode_t kc = min; kc <= max; kc++) {
        if (kc < 8 || kc == lvl3_fake || kc == mdsw_fake)
            continue;
        if (key_has_sym_level0(map, kc, group, target)) {
            *out_key = kc - 8;
            return TRUE;
        }
    }
    if (lvl3_fake != XKB_KEYCODE_INVALID && lvl3_fake >= 8 &&
        key_has_sym_level0(map, lvl3_fake, group, target)) {
        *out_key = lvl3_fake - 8;
        return TRUE;
    }
    if (mdsw_fake != XKB_KEYCODE_INVALID && mdsw_fake >= 8 &&
        key_has_sym_level0(map, mdsw_fake, group, target)) {
        *out_key = mdsw_fake - 8;
        return TRUE;
    }
    return FALSE;
}

static gboolean find_level3_key(struct xkb_keymap *map, xkb_layout_index_t group, uint32_t *out_key) {
    if (!map)
        return FALSE;
    if (find_level3_sym(map, group, XKB_KEY_ISO_Level3_Shift, out_key))
        return TRUE;
    if (find_level3_sym(map, group, XKB_KEY_Mode_switch, out_key))
        return TRUE;
    /* Fall back to KEY_RIGHTALT only when it is in the keymap and actually sets Mod5
     * without Alt (Mod1) in the active layout group. */
    xkb_keycode_t ralt = KEY_RIGHTALT + 8;
    if (ralt >= xkb_keymap_min_keycode(map) && ralt <= xkb_keymap_max_keycode(map)) {
        /* XKB_MOD_NAME_MOD5 / XKB_MOD_NAME_MOD1 were added in libxkbcommon 1.8; use literal names for 1.6+ compat. */
        xkb_mod_index_t mod5 = xkb_keymap_mod_get_index(map, "Mod5");
        xkb_mod_index_t mod1 = xkb_keymap_mod_get_index(map, "Mod1");
        if (mod5 != XKB_MOD_INVALID) {
            struct xkb_state *st = xkb_state_new(map);
            if (st) {
                xkb_state_update_mask(st, 0, 0, 0, 0, 0, group);
                xkb_state_update_key(st, ralt, XKB_KEY_DOWN);
                gboolean ok = xkb_state_mod_index_is_active(st, mod5, XKB_STATE_MODS_EFFECTIVE) > 0 &&
                              (mod1 == XKB_MOD_INVALID ||
                               xkb_state_mod_index_is_active(st, mod1, XKB_STATE_MODS_EFFECTIVE) <= 0);
                xkb_state_unref(st);
                if (ok) {
                    *out_key = KEY_RIGHTALT;
                    return TRUE;
                }
            }
        }
    }
    return FALSE;
}

static gboolean is_level3_keycode(uint32_t key) {
    if (!xkb_keymap)
        return FALSE;
    xkb_layout_index_t group = active_layout_group();
    xkb_keycode_t kc = key + 8;
    if (kc < xkb_keymap_min_keycode(xkb_keymap) || kc > xkb_keymap_max_keycode(xkb_keymap))
        return FALSE;
    if (key_has_sym_level0(xkb_keymap, kc, group, XKB_KEY_ISO_Level3_Shift) ||
        key_has_sym_level0(xkb_keymap, kc, group, XKB_KEY_Mode_switch))
        return TRUE;
    uint32_t l3 = 0;
    return find_level3_key(xkb_keymap, group, &l3) && l3 == key;
}

static gboolean keysym_find_in_group(xkb_keysym_t target, xkb_layout_index_t group,
                                     gboolean has_level3, uint32_t *key,
                                     gboolean *need_shift, gboolean *need_level3) {
    if (target == XKB_KEY_ISO_Level3_Shift || target == XKB_KEY_Mode_switch) {
        uint32_t l3 = 0;
        if (find_level3_sym(xkb_keymap, group, target, &l3)) {
            *key = l3;
            *need_shift = FALSE;
            *need_level3 = FALSE;
            return TRUE;
        }
    }
    xkb_keycode_t min = xkb_keymap_min_keycode(xkb_keymap);
    xkb_keycode_t max = xkb_keymap_max_keycode(xkb_keymap);
    xkb_level_index_t max_level = has_level3 ? 4 : 2;
    /* Prefer standard keycodes (<= 255, which also work in XWayland) over extended keys (> 255,
     * such as I443 EuroSign) before falling back to extended keycodes. */
    for (int pass = 0; pass < 2; pass++) {
        xkb_keycode_t lo = pass == 0 ? (min < 8 ? 8 : min) : 256;
        xkb_keycode_t hi = pass == 0 ? (max < 255 ? max : 255) : max;
        if (lo > hi)
            continue;
        for (xkb_level_index_t level = 0; level < max_level; level++) {
            for (xkb_keycode_t kc = lo; kc <= hi; kc++) {
                const xkb_keysym_t *syms = NULL;
                int n = xkb_keymap_key_get_syms_by_level(xkb_keymap, kc, group, level, &syms);
                for (int i = 0; i < n; i++) {
                    if (syms[i] == target) {
                        *key = kc - 8;
                        *need_shift = (level == 1 || level == 3);
                        *need_level3 = (level == 2 || level == 3);
                        return TRUE;
                    }
                }
            }
        }
    }
    return FALSE;
}

/* Finds the evdev keycode and synthetic modifiers (Shift, Level3/AltGr) that type `keysym`
 * in the seat's active layout group (falling back to group 0) across levels 0..3.
 * Unicode keysyms (0x01000000 | cp) and named XKB keysyms are normalized against each other
 * within the active layout; keysyms absent from the active layout return FALSE cleanly.
 * A temporary one-key XKB map is not used because Smithay broadcasts non-seat virtual
 * keyboard keymaps to every wl_keyboard (clobbering kb_keymap() and other clients) and
 * drops seat-keyboard routing on the virtual keyboard. */
static gboolean keysym_to_key(uint32_t keysym, uint32_t *key, gboolean *need_shift,
                              gboolean *need_level3, uint32_t *level3_key) {
    if (!xkb_keymap || keysym == XKB_KEY_NoSymbol)
        return FALSE;
    xkb_layout_index_t group = active_layout_group();
    uint32_t l3 = 0;
    gboolean has_level3 = find_level3_key(xkb_keymap, group, &l3);
    if (level3_key)
        *level3_key = has_level3 ? l3 : 0;

    if (keysym_find_in_group(keysym, group, has_level3, key, need_shift, need_level3))
        return TRUE;

    uint32_t cp = xkb_keysym_to_utf32(keysym);
    if (cp != 0) {
        xkb_keysym_t canonical = xkb_utf32_to_keysym(cp);
        if (canonical != XKB_KEY_NoSymbol && canonical != keysym &&
            keysym_find_in_group(canonical, group, has_level3, key, need_shift, need_level3))
            return TRUE;
        xkb_keysym_t unicode_sym = 0x01000000u | cp;
        if (unicode_sym != keysym && unicode_sym != canonical &&
            keysym_find_in_group(unicode_sym, group, has_level3, key, need_shift, need_level3))
            return TRUE;
    }
    return FALSE;
}

static gboolean client_level3_held(const Session *s) {
    return s->client_level3_count > 0;
}

static void client_level3_add(Session *s, uint32_t key) {
    for (guint i = 0; i < s->client_level3_count; i++) {
        if (s->client_level3_keys[i] == key)
            return;
    }
    if (s->client_level3_count < G_N_ELEMENTS(s->client_level3_keys))
        s->client_level3_keys[s->client_level3_count++] = key;
}

static gboolean client_level3_remove(Session *s, uint32_t key) {
    for (guint i = 0; i < s->client_level3_count; i++) {
        if (s->client_level3_keys[i] == key) {
            s->client_level3_keys[i] = s->client_level3_keys[--s->client_level3_count];
            return TRUE;
        }
    }
    return FALSE;
}

static void send_client_keycode(Session *s, guint32 t, uint32_t key, gboolean pressed) {
    if (pressed) {
        if (key == KEY_LEFTSHIFT) {
            s->client_shift_mask |= SHIFT_LEFT_BIT;
            if (s->synth_shift_down) {
                /* Key is already down on the virtual keyboard; transfer ownership to client. */
                s->synth_shift_down = FALSE;
                return;
            }
        } else if (key == KEY_RIGHTSHIFT) {
            s->client_shift_mask |= SHIFT_RIGHT_BIT;
        } else if (is_level3_keycode(key)) {
            client_level3_add(s, key);
            if (s->synth_level3_down && s->synth_level3_key == key) {
                s->synth_level3_down = FALSE;
                s->synth_level3_key = 0;
                return;
            }
        }
        zwp_virtual_keyboard_v1_key(s->keyboard, t, key, 1);
    } else {
        if (key == KEY_LEFTSHIFT) {
            gboolean held = (s->client_shift_mask & SHIFT_LEFT_BIT) != 0;
            s->client_shift_mask &= (guint8)~SHIFT_LEFT_BIT;
            if (!held && s->synth_shift_down)
                return;
        } else if (key == KEY_RIGHTSHIFT) {
            s->client_shift_mask &= (guint8)~SHIFT_RIGHT_BIT;
        } else if (!client_level3_remove(s, key)) {
            if (s->synth_level3_down && s->synth_level3_key == key)
                return;
        }
        zwp_virtual_keyboard_v1_key(s->keyboard, t, key, 0);
    }
}

static void active_keysym_set(Session *s, uint32_t keysym, uint32_t keycode,
                              gboolean need_shift, gboolean need_level3, gboolean is_mod_key) {
    for (guint i = 0; i < s->active_keysym_count; i++) {
        if (s->active_keysyms[i].keysym == keysym) {
            s->active_keysyms[i].keycode = keycode;
            s->active_keysyms[i].need_shift = need_shift;
            s->active_keysyms[i].need_level3 = need_level3;
            s->active_keysyms[i].is_mod_key = is_mod_key;
            return;
        }
    }
    if (s->active_keysym_count < MAX_ACTIVE_KEYSYMS) {
        s->active_keysyms[s->active_keysym_count++] = (ActiveKeysym){
            .keysym = keysym,
            .keycode = keycode,
            .need_shift = need_shift,
            .need_level3 = need_level3,
            .is_mod_key = is_mod_key,
        };
    }
}

static gboolean active_keysym_take(Session *s, uint32_t keysym, ActiveKeysym *out) {
    for (guint i = 0; i < s->active_keysym_count; i++) {
        if (s->active_keysyms[i].keysym == keysym) {
            *out = s->active_keysyms[i];
            s->active_keysyms[i] = s->active_keysyms[--s->active_keysym_count];
            return TRUE;
        }
    }
    return FALSE;
}

static void notify_keysym(Session *s, guint32 t, gint32 raw_keysym, guint32 state) {
    if (raw_keysym <= 0)
        return;
    uint32_t keysym = (uint32_t)raw_keysym;
    if (state) {
        uint32_t key = 0, level3_key = 0;
        gboolean need_shift = FALSE, need_level3 = FALSE;
        if (!keysym_to_key(keysym, &key, &need_shift, &need_level3, &level3_key))
            return;
        gboolean is_mod = !need_shift && !need_level3 &&
                          (key == KEY_LEFTSHIFT || key == KEY_RIGHTSHIFT || is_level3_keycode(key));
        if (is_mod) {
            send_client_keycode(s, t, key, TRUE);
            active_keysym_set(s, keysym, key, FALSE, FALSE, TRUE);
            return;
        }
        if (need_shift) {
            if (s->client_shift_mask == 0 && !s->synth_shift_down) {
                zwp_virtual_keyboard_v1_key(s->keyboard, t, KEY_LEFTSHIFT, 1);
                s->synth_shift_down = TRUE;
            }
        } else if (s->synth_shift_down) {
            zwp_virtual_keyboard_v1_key(s->keyboard, t, KEY_LEFTSHIFT, 0);
            s->synth_shift_down = FALSE;
        }
        if (need_level3) {
            if (!client_level3_held(s)) {
                if (s->synth_level3_down && s->synth_level3_key != level3_key) {
                    zwp_virtual_keyboard_v1_key(s->keyboard, t, s->synth_level3_key, 0);
                    s->synth_level3_down = FALSE;
                }
                if (!s->synth_level3_down) {
                    zwp_virtual_keyboard_v1_key(s->keyboard, t, level3_key, 1);
                    s->synth_level3_down = TRUE;
                    s->synth_level3_key = level3_key;
                }
            }
        } else if (s->synth_level3_down) {
            zwp_virtual_keyboard_v1_key(s->keyboard, t, s->synth_level3_key, 0);
            s->synth_level3_down = FALSE;
            s->synth_level3_key = 0;
        }
        zwp_virtual_keyboard_v1_key(s->keyboard, t, key, 1);
        active_keysym_set(s, keysym, key, need_shift, need_level3, FALSE);
    } else {
        ActiveKeysym ak;
        if (active_keysym_take(s, keysym, &ak)) {
            if (ak.is_mod_key) {
                send_client_keycode(s, t, ak.keycode, FALSE);
                return;
            }
            zwp_virtual_keyboard_v1_key(s->keyboard, t, ak.keycode, 0);
            gboolean still_shift = FALSE, still_level3 = FALSE;
            for (guint i = 0; i < s->active_keysym_count; i++) {
                if (!s->active_keysyms[i].is_mod_key) {
                    if (s->active_keysyms[i].need_shift)
                        still_shift = TRUE;
                    if (s->active_keysyms[i].need_level3)
                        still_level3 = TRUE;
                }
            }
            if (s->synth_shift_down && !still_shift) {
                zwp_virtual_keyboard_v1_key(s->keyboard, t, KEY_LEFTSHIFT, 0);
                s->synth_shift_down = FALSE;
            }
            if (s->synth_level3_down && !still_level3) {
                zwp_virtual_keyboard_v1_key(s->keyboard, t, s->synth_level3_key, 0);
                s->synth_level3_down = FALSE;
                s->synth_level3_key = 0;
            }
        } else {
            uint32_t key = 0, level3_key = 0;
            gboolean need_shift = FALSE, need_level3 = FALSE;
            if (!keysym_to_key(keysym, &key, &need_shift, &need_level3, &level3_key))
                return;
            gboolean is_mod = !need_shift && !need_level3 &&
                              (key == KEY_LEFTSHIFT || key == KEY_RIGHTSHIFT || is_level3_keycode(key));
            if (is_mod)
                send_client_keycode(s, t, key, FALSE);
            else
                zwp_virtual_keyboard_v1_key(s->keyboard, t, key, 0);
        }
    }
}

static void notify(Session *s, const char *method, GVariant *params) {
    guint32 t = now_ms();
    if (g_strcmp0(method, "NotifyPointerMotion") == 0 && s->pointer) {
        double dx, dy;
        g_variant_get(params, "(o@a{sv}dd)", NULL, NULL, &dx, &dy);
        zwlr_virtual_pointer_v1_motion(s->pointer, t, wl_fixed_from_double(dx), wl_fixed_from_double(dy));
        zwlr_virtual_pointer_v1_frame(s->pointer);
    } else if (g_strcmp0(method, "NotifyPointerMotionAbsolute") == 0) {
        guint32 stream;
        double x, y;
        g_variant_get(params, "(o@a{sv}udd)", NULL, NULL, &stream, &x, &y);
        for (guint i = 0; i < s->streams->len; i++) {
            Stream *st = &g_array_index(s->streams, Stream, i);
            if (st->node == stream && st->pointer && st->w > 0 && st->h > 0) {
                zwlr_virtual_pointer_v1_motion_absolute(st->pointer, t, (uint32_t)CLAMP(x, 0, st->w),
                                                        (uint32_t)CLAMP(y, 0, st->h), st->w, st->h);
                zwlr_virtual_pointer_v1_frame(st->pointer);
                break;
            }
        }
    } else if (g_strcmp0(method, "NotifyPointerButton") == 0 && s->pointer) {
        gint32 button;
        guint32 state;
        g_variant_get(params, "(o@a{sv}iu)", NULL, NULL, &button, &state);
        zwlr_virtual_pointer_v1_button(s->pointer, t, button,
                                       state ? WL_POINTER_BUTTON_STATE_PRESSED : WL_POINTER_BUTTON_STATE_RELEASED);
        zwlr_virtual_pointer_v1_frame(s->pointer);
    } else if (g_strcmp0(method, "NotifyPointerAxis") == 0 && s->pointer) {
        GVariant *options;
        double dx, dy;
        gboolean finish = FALSE;
        g_variant_get(params, "(o@a{sv}dd)", NULL, &options, &dx, &dy);
        g_variant_lookup(options, "finish", "b", &finish);
        g_variant_unref(options);
        zwlr_virtual_pointer_v1_axis_source(s->pointer, WL_POINTER_AXIS_SOURCE_FINGER);
        if (dy != 0)
            zwlr_virtual_pointer_v1_axis(s->pointer, t, WL_POINTER_AXIS_VERTICAL_SCROLL, wl_fixed_from_double(dy));
        if (dx != 0)
            zwlr_virtual_pointer_v1_axis(s->pointer, t, WL_POINTER_AXIS_HORIZONTAL_SCROLL, wl_fixed_from_double(dx));
        if (finish) {
            zwlr_virtual_pointer_v1_axis_stop(s->pointer, t, WL_POINTER_AXIS_VERTICAL_SCROLL);
            zwlr_virtual_pointer_v1_axis_stop(s->pointer, t, WL_POINTER_AXIS_HORIZONTAL_SCROLL);
        }
        zwlr_virtual_pointer_v1_frame(s->pointer);
    } else if (g_strcmp0(method, "NotifyPointerAxisDiscrete") == 0 && s->pointer) {
        guint32 axis;
        gint32 steps;
        g_variant_get(params, "(o@a{sv}ui)", NULL, NULL, &axis, &steps);
        zwlr_virtual_pointer_v1_axis_source(s->pointer, WL_POINTER_AXIS_SOURCE_WHEEL);
        zwlr_virtual_pointer_v1_axis_discrete(s->pointer, t,
                                              axis ? WL_POINTER_AXIS_HORIZONTAL_SCROLL : WL_POINTER_AXIS_VERTICAL_SCROLL,
                                              wl_fixed_from_double(steps * 15.0), steps);
        zwlr_virtual_pointer_v1_frame(s->pointer);
    } else if (g_strcmp0(method, "NotifyKeyboardKeycode") == 0 && s->keyboard) {
        gint32 key;
        guint32 state;
        g_variant_get(params, "(o@a{sv}iu)", NULL, NULL, &key, &state);
        if (key >= 0)
            send_client_keycode(s, t, (uint32_t)key, state != 0);
    } else if (g_strcmp0(method, "NotifyKeyboardKeysym") == 0 && s->keyboard) {
        gint32 keysym;
        guint32 state;
        g_variant_get(params, "(o@a{sv}iu)", NULL, NULL, &keysym, &state);
        notify_keysym(s, t, keysym, state);
    }
    if (wl)
        wl_display_flush(wl);
}

/* ---- the interfaces --------------------------------------------------------------------- */

static Call *call_new(GDBusMethodInvocation *inv, const char *handle, Consent consent,
                      const char *session, const char *app_id) {
    Call *call = g_new0(Call, 1);
    call->refcount = 1;
    call->inv = inv;
    call->consent = consent;
    call->handle = g_strdup(handle);
    call->session = g_strdup(session);
    call->app_id = g_strdup(app_id);
    GError *err = NULL;
    call->req_reg_id = g_dbus_connection_register_object(
        conn, handle, g_dbus_node_info_lookup_interface(node, REQUEST_IFACE),
        &vtable, NULL, NULL, &err);
    if (!call->req_reg_id && err) {
        g_printerr("[infynitae-portal] remote desktop: Request %s not registered: %s\n",
                   handle, err->message);
        g_clear_error(&err);
    }
    return call;
}

static char *portal_owner = NULL;
static gboolean portal_owner_known = FALSE;
static guint portal_watch_id = 0;

static void on_portal_appeared(GDBusConnection *c, const gchar *name, const gchar *owner, gpointer data) {
    (void)name;
    (void)data;
    if (c != conn)
        return;
    g_free(portal_owner);
    portal_owner = g_strdup(owner);
    portal_owner_known = TRUE;
}

static void on_portal_vanished(GDBusConnection *c, const gchar *name, gpointer data) {
    (void)name;
    (void)data;
    if (c != conn)
        return;
    g_clear_pointer(&portal_owner, g_free);
    portal_owner_known = TRUE;
}

/* Whether `sender` is xdg-desktop-portal, the only caller a portal backend serves: the app id
 * it passes is the one it checked; any other caller could name any app. Uses the cached bus
 * watch owner on the main connection so high-rate remote-desktop input never blocks on D-Bus. */
gboolean from_portal(GDBusConnection *c, const gchar *sender) {
    if (c == conn && portal_owner_known) {
        return portal_owner != NULL && g_strcmp0(portal_owner, sender) == 0;
    }
    GVariant *ret = g_dbus_connection_call_sync(c, "org.freedesktop.DBus", "/org/freedesktop/DBus",
                                                "org.freedesktop.DBus", "GetNameOwner",
                                                g_variant_new("(s)", "org.freedesktop.portal.Desktop"),
                                                G_VARIANT_TYPE("(s)"), G_DBUS_CALL_FLAGS_NONE, 2000,
                                                NULL, NULL);
    if (!ret)
        return FALSE;
    const char *owner;
    g_variant_get(ret, "(&s)", &owner);
    gboolean yes = g_strcmp0(owner, sender) == 0;
    if (c == conn) {
        g_free(portal_owner);
        portal_owner = g_strdup(owner);
        portal_owner_known = TRUE;
    }
    g_variant_unref(ret);
    return yes;
}

static void method_call(GDBusConnection *c, const gchar *sender, const gchar *path,
                        const gchar *iface, const gchar *method, GVariant *params,
                        GDBusMethodInvocation *inv, gpointer data) {
    if (!from_portal(c, sender)) {
        g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.AccessDenied",
                                                   "only xdg-desktop-portal may call this");
        return;
    }
    if (g_strcmp0(iface, REQUEST_IFACE) == 0) {
        if (g_strcmp0(method, "Close") != 0) {
            g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.UnknownMethod",
                                                       "Unknown method");
            return;
        }
        Session *s = session_find_by_request(path);
        g_dbus_method_invocation_return_value(inv, NULL);
        if (s && s->starting)
            call_cancel(s, s->starting);
        return;
    }
    if (g_strcmp0(iface, SESSION_IFACE) == 0) {
        Session *s = session_find(path);
        if (s)
            session_end(s, FALSE);
        g_dbus_method_invocation_return_value(inv, NULL);
        return;
    }

    if (g_str_has_prefix(method, "Notify")) {
        const char *session;
        g_variant_get_child(params, 0, "&o", &session);
        Session *s = session_find(session);
        if (s && s->remote && s->started)
            notify(s, method, params);
        g_dbus_method_invocation_return_value(inv, NULL);
        return;
    }

    const char *handle, *session, *app_id, *parent = "";
    GVariant *options;
    if (g_strcmp0(method, "Start") == 0)
        g_variant_get(params, "(&o&o&s&s@a{sv})", &handle, &session, &app_id, &parent, &options);
    else
        g_variant_get(params, "(&o&o&s@a{sv})", &handle, &session, &app_id, &options);
    Session *s = session_find(session);

    if (g_strcmp0(iface, RD_IFACE) == 0) {
        if (g_strcmp0(method, "CreateSession") == 0) {
            if (!s)
                session_new(session, app_id, TRUE);
            reply(inv, 0, NULL);
        } else if (g_strcmp0(method, "SelectDevices") == 0) {
            if (!s || !s->remote || s->starting || s->started) {
                reply(inv, 2, NULL);
            } else {
                guint32 types = DEVICE_KEYBOARD | DEVICE_POINTER;
                g_variant_lookup(options, "types", "u", &types);
                s->devices = types & (DEVICE_KEYBOARD | DEVICE_POINTER);
                reply(inv, 0, NULL);
            }
        } else if (g_strcmp0(method, "Start") == 0) {
            if (!s || !s->remote || s->starting || s->started) {
                reply(inv, 2, NULL);
            } else {
                if (!s->devices)
                    s->devices = DEVICE_KEYBOARD | DEVICE_POINTER;
                Call *call = call_new(inv, handle, CONSENT_INPUT, session, app_id);
                s->starting = call;
                if (always_allowed(CONSENT_INPUT, app_id))
                    start_after_consent(call);
                else
                    ask(call);
            }
        }
    } else if (g_strcmp0(iface, SC_IFACE) == 0) {
        if (g_strcmp0(method, "CreateSession") == 0) {
            if (!s)
                s = session_new(session, app_id, FALSE);
            if (!s->cast)
                s->cast = cast_new();
            gboolean ok = s->cast != NULL;
            if (!ok)
                session_end(s, FALSE);
            reply(inv, ok ? 0 : 2, NULL);
        } else if (g_strcmp0(method, "SelectSources") == 0) {
            if (!s || s->starting || s->started) {
                reply(inv, 2, NULL);
            } else {
                /* a remote desktop session gets its cast at its sources */
                if (!s->cast)
                    s->cast = cast_new();
                if (s->cast)
                    cast_select(s->cast, options);
                reply(inv, s->cast ? 0 : 2, NULL);
            }
        } else if (g_strcmp0(method, "Start") == 0) {
            if (!s || !s->cast || s->remote || s->starting || s->started) {
                reply(inv, 2, NULL);
            } else {
                /* a screen share asks you first, once per app (owner, 2026-10-31) */
                Call *call = call_new(inv, handle, CONSENT_SCREEN, session, app_id);
                s->starting = call;
                if (always_allowed(CONSENT_SCREEN, app_id))
                    start_after_consent(call);
                else
                    ask(call);
            }
        }
    }
    g_variant_unref(options);
}

static GVariant *get_property(GDBusConnection *c, const gchar *sender, const gchar *path,
                              const gchar *iface, const gchar *prop, GError **error, gpointer data) {
    if (g_strcmp0(iface, RD_IFACE) == 0) {
        if (g_strcmp0(prop, "AvailableDeviceTypes") == 0)
            return g_variant_new_uint32(DEVICE_KEYBOARD | DEVICE_POINTER);
        return g_variant_new_uint32(1);
    }
    if (g_strcmp0(iface, SC_IFACE) == 0) {
        if (g_strcmp0(prop, "AvailableSourceTypes") == 0)
            return g_variant_new_uint32(CAST_MONITOR | CAST_WINDOW);
        if (g_strcmp0(prop, "AvailableCursorModes") == 0)
            return g_variant_new_uint32(CURSOR_HIDDEN | CURSOR_EMBEDDED);
        /* 3: no persist_mode (version 4), so an app asks for its source each time */
        return g_variant_new_uint32(3);
    }
    return g_variant_new_uint32(1);
}

void remote_desktop_init(GDBusConnection *connection, const char *object_path) {
    if (portal_watch_id) {
        g_bus_unwatch_name(portal_watch_id);
        portal_watch_id = 0;
    }
    g_clear_pointer(&portal_owner, g_free);
    portal_owner_known = FALSE;
    conn = connection;
    portal_watch_id = g_bus_watch_name_on_connection(conn, "org.freedesktop.portal.Desktop",
                                                     G_BUS_NAME_WATCHER_FLAGS_NONE,
                                                     on_portal_appeared, on_portal_vanished, NULL, NULL);
    GError *error = NULL;
    node = g_dbus_node_info_new_for_xml(rd_xml, &error);
    if (!node) {
        g_printerr("[infynitae-portal] remote desktop: %s\n", error->message);
        g_clear_error(&error);
        return;
    }
    const char *ifaces[] = { RD_IFACE, SC_IFACE };
    for (size_t i = 0; i < 2; i++) {
        if (!g_dbus_connection_register_object(conn, object_path,
                                               g_dbus_node_info_lookup_interface(node, ifaces[i]),
                                               &vtable, NULL, NULL, &error)) {
            g_printerr("[infynitae-portal] %s not registered: %s\n", ifaces[i], error->message);
            g_clear_error(&error);
        }
    }
}
