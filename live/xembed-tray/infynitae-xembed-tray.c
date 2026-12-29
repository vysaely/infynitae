/*
 * infynitae-xembed-tray: bridges X11 XEmbed system tray icons (Wine/Proton, Java, legacy X11
 * apps) into org.kde.StatusNotifierItem objects registered with org.kde.StatusNotifierWatcher
 * (served by infynitae-edge).
 *
 * Without a _NET_SYSTEM_TRAY_S0 owner on XWayland, Wine falls back to opening its own floating
 * standalone tray bar. Claiming _NET_SYSTEM_TRAY_S0 and reparenting docked icons into an
 * unmapped container window prevents both Wine's standalone bar and xwayland-satellite from
 * mapping phantom container windows onto the Wayland canvas.
 *
 * Each docked icon gets its own private session D-Bus connection serving /StatusNotifierItem so
 * disconnecting cleanly triggers NameOwnerChanged -> StatusNotifierItemUnregistered on any SNI
 * watcher. Left/middle/right clicks (Activate/SecondaryActivate/ContextMenu) forward synthetic
 * X11 button press+release events to the docked icon window.
 */

#include <cairo.h>
#include <ctype.h>
#include <errno.h>
#include <gio/gio.h>
#include <glib-unix.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <xcb/res.h>
#include <xcb/xcb.h>

#define SYSTEM_TRAY_REQUEST_DOCK 0
#define XEMBED_EMBEDDED_NOTIFY   0
#define XEMBED_VERSION           0
#define XEMBED_MAPPED            1u
#define ICON_BOX_SIZE            24
#define MAX_ICON_DIM             512
#define WATCHER_NAME             "org.kde.StatusNotifierWatcher"
#define WATCHER_PATH             "/StatusNotifierWatcher"
#define ITEM_PATH                "/StatusNotifierItem"
#define ITEM_IFACE               "org.kde.StatusNotifierItem"

static const char SNI_XML[] =
    "<node>"
    "  <interface name='org.kde.StatusNotifierItem'>"
    "    <method name='Activate'>"
    "      <arg name='x' type='i' direction='in'/>"
    "      <arg name='y' type='i' direction='in'/>"
    "    </method>"
    "    <method name='SecondaryActivate'>"
    "      <arg name='x' type='i' direction='in'/>"
    "      <arg name='y' type='i' direction='in'/>"
    "    </method>"
    "    <method name='ContextMenu'>"
    "      <arg name='x' type='i' direction='in'/>"
    "      <arg name='y' type='i' direction='in'/>"
    "    </method>"
    "    <method name='Scroll'>"
    "      <arg name='delta' type='i' direction='in'/>"
    "      <arg name='orientation' type='s' direction='in'/>"
    "    </method>"
    "    <signal name='NewTitle'/>"
    "    <signal name='NewIcon'/>"
    "    <signal name='NewAttentionIcon'/>"
    "    <signal name='NewOverlayIcon'/>"
    "    <signal name='NewToolTip'/>"
    "    <signal name='NewStatus'>"
    "      <arg name='status' type='s'/>"
    "    </signal>"
    "    <property name='Category' type='s' access='read'/>"
    "    <property name='Id' type='s' access='read'/>"
    "    <property name='Title' type='s' access='read'/>"
    "    <property name='Status' type='s' access='read'/>"
    "    <property name='WindowId' type='u' access='read'/>"
    "    <property name='IconName' type='s' access='read'/>"
    "    <property name='IconPixmap' type='a(iiay)' access='read'/>"
    "    <property name='OverlayIconName' type='s' access='read'/>"
    "    <property name='OverlayIconPixmap' type='a(iiay)' access='read'/>"
    "    <property name='AttentionIconName' type='s' access='read'/>"
    "    <property name='AttentionIconPixmap' type='a(iiay)' access='read'/>"
    "    <property name='IconThemePath' type='s' access='read'/>"
    "    <property name='ItemIsMenu' type='b' access='read'/>"
    "    <property name='ToolTip' type='(sa(iiay)ss)' access='read'/>"
    "  </interface>"
    "</node>";

typedef struct {
    xcb_window_t win;
    GDBusConnection *bus;
    guint reg_id;
    char *id;
    char *title;
    char *status;
    char *icon_name;
    char *png_path;
    uint32_t icon_gen;
    uint32_t pixmap_w;
    uint32_t pixmap_h;
    uint8_t *pixmap_be; /* big-endian ARGB32 bytes for SNI IconPixmap */
    size_t pixmap_len;
    gboolean ready;
    gboolean needs_sibling_refresh;
    guint refresh_source;
} TrayIcon;

typedef struct {
    xcb_connection_t *conn;
    xcb_screen_t *screen;
    int screen_num;
    xcb_window_t root;
    xcb_window_t selection_win;
    xcb_window_t container_win;
    gboolean has_xres;
    xcb_timestamp_t base_ts;
    gint64 base_mono_ms;
    xcb_generic_event_t *pending_ev;

    xcb_atom_t atom_tray_sel;
    xcb_atom_t atom_tray_opcode;
    xcb_atom_t atom_tray_orient;
    xcb_atom_t atom_tray_visual;
    xcb_atom_t atom_manager;
    xcb_atom_t atom_xembed;
    xcb_atom_t atom_xembed_info;
    xcb_atom_t atom_net_wm_name;
    xcb_atom_t atom_utf8_string;
    xcb_atom_t atom_net_wm_icon;
    xcb_atom_t atom_net_wm_pid;
    xcb_atom_t atom_wm_state;

    GDBusConnection *ctrl_bus;
    GDBusNodeInfo *sni_node;
    char *bus_addr;
    char *icon_dir;
    GHashTable *icons; /* xcb_window_t (GUINT_TO_POINTER) -> TrayIcon* */
    GMainLoop *loop;
    int exit_code;
} State;

static State g_st;

static xcb_atom_t intern_atom(xcb_connection_t *c, const char *name) {
    xcb_intern_atom_reply_t *r =
        xcb_intern_atom_reply(c, xcb_intern_atom(c, 0, (uint16_t)strlen(name), name), NULL);
    if (!r)
        return XCB_ATOM_NONE;
    xcb_atom_t a = r->atom;
    free(r);
    return a;
}

static void note_server_timestamp(State *st, xcb_timestamp_t ts) {
    if (ts == XCB_CURRENT_TIME)
        return;
    st->base_ts = ts;
    st->base_mono_ms = g_get_monotonic_time() / 1000;
}

static xcb_timestamp_t current_x11_ts(State *st) {
    if (st->base_ts == XCB_CURRENT_TIME)
        return (xcb_timestamp_t)(g_get_monotonic_time() / 1000);
    gint64 delta = (g_get_monotonic_time() / 1000) - st->base_mono_ms;
    if (delta < 0)
        delta = 0;
    return st->base_ts + (xcb_timestamp_t)delta;
}

/* Called only once at startup before any icons exist, to sync with the X server clock. */
static xcb_timestamp_t fetch_initial_timestamp(State *st) {
    xcb_change_property(st->conn, XCB_PROP_MODE_APPEND, st->selection_win,
                        st->atom_tray_orient, XCB_ATOM_CARDINAL, 32, 0, NULL);
    xcb_flush(st->conn);

    for (int i = 0; i < 64; i++) {
        xcb_generic_event_t *ev = xcb_poll_for_event(st->conn);
        if (!ev) {
            usleep(1000);
            continue;
        }
        uint8_t kind = ev->response_type & 0x7f;
        if (kind == XCB_PROPERTY_NOTIFY) {
            xcb_property_notify_event_t *pe = (xcb_property_notify_event_t *)ev;
            if (pe->window == st->selection_win && pe->time != XCB_CURRENT_TIME) {
                note_server_timestamp(st, pe->time);
                free(ev);
                return st->base_ts;
            }
        }
        free(ev);
    }
    return current_x11_ts(st);
}

static xcb_visualid_t find_argb32_visual(xcb_screen_t *screen) {
    xcb_depth_iterator_t di = xcb_screen_allowed_depths_iterator(screen);
    for (; di.rem; xcb_depth_next(&di)) {
        if (di.data->depth != 32)
            continue;
        xcb_visualtype_iterator_t vi = xcb_depth_visuals_iterator(di.data);
        for (; vi.rem; xcb_visualtype_next(&vi)) {
            if (vi.data->_class == XCB_VISUAL_CLASS_TRUE_COLOR)
                return vi.data->visual_id;
        }
    }
    return screen->root_visual;
}

static uint32_t window_client_pid(State *st, xcb_window_t win) {
    if (st->has_xres) {
        xcb_res_client_id_spec_t spec = {
            .client = win,
            .mask = XCB_RES_CLIENT_ID_MASK_LOCAL_CLIENT_PID,
        };
        xcb_res_query_client_ids_reply_t *r =
            xcb_res_query_client_ids_reply(st->conn, xcb_res_query_client_ids(st->conn, 1, &spec), NULL);
        if (r) {
            uint32_t pid = 0;
            for (xcb_res_client_id_value_iterator_t it = xcb_res_query_client_ids_ids_iterator(r);
                 it.rem; xcb_res_client_id_value_next(&it)) {
                if ((it.data->spec.mask & XCB_RES_CLIENT_ID_MASK_LOCAL_CLIENT_PID) &&
                    xcb_res_client_id_value_value_length(it.data) >= 1) {
                    pid = xcb_res_client_id_value_value(it.data)[0];
                    break;
                }
            }
            free(r);
            if (pid > 0)
                return pid;
        }
    }
    if (st->atom_net_wm_pid == XCB_ATOM_NONE)
        return 0;
    xcb_get_property_reply_t *r = xcb_get_property_reply(
        st->conn, xcb_get_property(st->conn, 0, win, st->atom_net_wm_pid, XCB_ATOM_CARDINAL, 0, 1), NULL);
    if (!r)
        return 0;
    uint32_t pid = 0;
    if (r->format == 32 && xcb_get_property_value_length(r) >= 4)
        pid = *(const uint32_t *)xcb_get_property_value(r);
    free(r);
    return pid;
}

static uint32_t proc_ppid(uint32_t pid) {
    if (pid <= 1)
        return 0;
    char path[64];
    snprintf(path, sizeof(path), "/proc/%u/stat", pid);
    FILE *f = fopen(path, "r");
    if (!f)
        return 0;
    char buf[512];
    size_t n = fread(buf, 1, sizeof(buf) - 1, f);
    fclose(f);
    buf[n] = '\0';
    /* comm may contain spaces or parens, so locate the last ')'. */
    char *rp = strrchr(buf, ')');
    if (!rp)
        return 0;
    char state = 0;
    unsigned int ppid = 0;
    if (sscanf(rp + 2, "%c %u", &state, &ppid) == 2)
        return (uint32_t)ppid;
    return 0;
}

static gboolean proc_is_explorer(uint32_t pid) {
    if (pid <= 1)
        return FALSE;
    char path[64];
    snprintf(path, sizeof(path), "/proc/%u/comm", pid);
    FILE *f = fopen(path, "r");
    if (!f)
        return FALSE;
    char comm[64] = {0};
    if (fgets(comm, sizeof(comm), f)) {
        comm[strcspn(comm, "\r\n")] = '\0';
    }
    fclose(f);
    return g_ascii_strcasecmp(comm, "explorer.exe") == 0;
}

static char *read_text_prop(xcb_connection_t *c, xcb_window_t win, xcb_atom_t prop, xcb_atom_t type) {
    if (prop == XCB_ATOM_NONE)
        return NULL;
    xcb_get_property_reply_t *r = xcb_get_property_reply(
        c, xcb_get_property(c, 0, win, prop, type, 0, 1024), NULL);
    if (!r)
        return NULL;
    int len = xcb_get_property_value_length(r);
    char *out = NULL;
    if (len > 0) {
        const char *val = (const char *)xcb_get_property_value(r);
        /* Trim trailing NULs and whitespace. */
        while (len > 0 && val[len - 1] == '\0')
            len--;
        if (len > 0) {
            char *raw = g_strndup(val, (gsize)len);
            if (g_utf8_validate(raw, -1, NULL)) {
                g_strstrip(raw);
                if (*raw)
                    out = raw;
                else
                    g_free(raw);
            } else {
                char *conv = g_convert(raw, -1, "UTF-8", "ISO-8859-1", NULL, NULL, NULL);
                g_free(raw);
                if (conv) {
                    g_strstrip(conv);
                    if (*conv)
                        out = conv;
                    else
                        g_free(conv);
                }
            }
        }
    }
    free(r);
    return out;
}

static char *read_window_title(State *st, xcb_window_t win) {
    char *t = read_text_prop(st->conn, win, st->atom_net_wm_name, st->atom_utf8_string);
    if (t)
        return t;
    return read_text_prop(st->conn, win, XCB_ATOM_WM_NAME, XCB_GET_PROPERTY_TYPE_ANY);
}

static void read_wm_class(xcb_connection_t *c, xcb_window_t win, char **inst_out, char **cls_out) {
    *inst_out = NULL;
    *cls_out = NULL;
    xcb_get_property_reply_t *r = xcb_get_property_reply(
        c, xcb_get_property(c, 0, win, XCB_ATOM_WM_CLASS, XCB_ATOM_STRING, 0, 256), NULL);
    if (!r)
        return;
    int len = xcb_get_property_value_length(r);
    const char *val = (const char *)xcb_get_property_value(r);
    if (len > 0 && val) {
        size_t p1 = 0;
        while (p1 < (size_t)len && val[p1] != '\0')
            p1++;
        if (p1 > 0)
            *inst_out = g_strndup(val, p1);
        size_t p2 = p1 + 1;
        if (p2 < (size_t)len) {
            size_t e2 = p2;
            while (e2 < (size_t)len && val[e2] != '\0')
                e2++;
            if (e2 > p2)
                *cls_out = g_strndup(val + p2, e2 - p2);
        }
    }
    free(r);
}

static gboolean is_generic_wine_class(const char *s) {
    if (!s || !*s)
        return TRUE;
    return g_ascii_strcasecmp(s, "steam_app_default") == 0 ||
           g_ascii_strcasecmp(s, "explorer.exe") == 0 ||
           g_ascii_strcasecmp(s, "wine") == 0;
}

/*
 * Decode _NET_WM_ICON from `win`, choosing the entry closest to 32 px (preferring >= 24 px).
 * Returns straight ARGB32 uint32 pixels in host byte order (caller frees with g_free).
 */
static uint32_t *read_net_wm_icon(State *st, xcb_window_t win, uint32_t *w_out, uint32_t *h_out) {
    *w_out = 0;
    *h_out = 0;
    if (st->atom_net_wm_icon == XCB_ATOM_NONE)
        return NULL;
    /* Cap read at 512 KiB (131072 CARDINALs), enough for standard 16..128 px icon sets. */
    xcb_get_property_reply_t *r = xcb_get_property_reply(
        st->conn, xcb_get_property(st->conn, 0, win, st->atom_net_wm_icon, XCB_ATOM_CARDINAL, 0, 131072),
        NULL);
    if (!r)
        return NULL;
    if (r->format != 32) {
        free(r);
        return NULL;
    }
    size_t count = (size_t)xcb_get_property_value_length(r) / sizeof(uint32_t);
    const uint32_t *data = (const uint32_t *)xcb_get_property_value(r);

    const uint32_t *best_px = NULL;
    uint32_t best_w = 0, best_h = 0;
    int best_score = G_MAXINT;

    size_t pos = 0;
    while (pos + 2 <= count) {
        uint32_t w = data[pos];
        uint32_t h = data[pos + 1];
        pos += 2;
        if (w == 0 || h == 0 || w > MAX_ICON_DIM || h > MAX_ICON_DIM)
            break;
        size_t npix = (size_t)w * (size_t)h;
        if (npix > count - pos)
            break;
        /* Prefer sizes around 32..48 px; penalize tiny icons slightly more than larger ones. */
        int dim = (int)(w > h ? w : h);
        int score = dim < 24 ? (48 - dim) * 4 : abs(dim - 32);
        if (score < best_score) {
            best_score = score;
            best_w = w;
            best_h = h;
            best_px = data + pos;
        }
        pos += npix;
    }

    uint32_t *copy = NULL;
    if (best_px && best_w > 0 && best_h > 0) {
        size_t bytes = (size_t)best_w * (size_t)best_h * sizeof(uint32_t);
        copy = g_malloc(bytes);
        memcpy(copy, best_px, bytes);
        *w_out = best_w;
        *h_out = best_h;
    }
    free(r);
    return copy;
}

static char *write_icon_png(State *st, xcb_window_t win, uint32_t gen,
                            const uint32_t *argb, uint32_t w, uint32_t h) {
    if (!st->icon_dir || !argb || w == 0 || h == 0)
        return NULL;
    if (g_mkdir_with_parents(st->icon_dir, 0700) != 0)
        return NULL;

    size_t npix = (size_t)w * (size_t)h;
    uint32_t *premul = g_malloc(npix * sizeof(uint32_t));
    for (size_t i = 0; i < npix; i++) {
        uint32_t p = argb[i];
        uint32_t a = (p >> 24) & 0xffu;
        uint32_t r = (((p >> 16) & 0xffu) * a + 127u) / 255u;
        uint32_t g = (((p >> 8) & 0xffu) * a + 127u) / 255u;
        uint32_t b = ((p & 0xffu) * a + 127u) / 255u;
        premul[i] = (a << 24) | (r << 16) | (g << 8) | b;
    }

    cairo_surface_t *surf = cairo_image_surface_create_for_data(
        (unsigned char *)premul, CAIRO_FORMAT_ARGB32, (int)w, (int)h, (int)(w * 4));
    if (cairo_surface_status(surf) != CAIRO_STATUS_SUCCESS) {
        cairo_surface_destroy(surf);
        g_free(premul);
        return NULL;
    }

    char *final_path = g_strdup_printf("%s/icon-0x%x-%u.png", st->icon_dir, win, gen);
    char *tmp_path = g_strdup_printf("%s.tmp", final_path);
    cairo_status_t status = cairo_surface_write_to_png(surf, tmp_path);
    cairo_surface_destroy(surf);
    g_free(premul);

    if (status != CAIRO_STATUS_SUCCESS) {
        unlink(tmp_path);
        g_free(tmp_path);
        g_free(final_path);
        return NULL;
    }
    chmod(tmp_path, 0600);
    if (rename(tmp_path, final_path) != 0) {
        unlink(tmp_path);
        g_free(tmp_path);
        g_free(final_path);
        return NULL;
    }
    g_free(tmp_path);
    return final_path;
}

static uint8_t *encode_argb_be(const uint32_t *argb, uint32_t w, uint32_t h, size_t *len_out) {
    size_t npix = (size_t)w * (size_t)h;
    size_t len = npix * 4;
    uint8_t *buf = g_malloc(len);
    for (size_t i = 0; i < npix; i++) {
        uint32_t p = argb[i];
        buf[i * 4 + 0] = (uint8_t)((p >> 24) & 0xffu);
        buf[i * 4 + 1] = (uint8_t)((p >> 16) & 0xffu);
        buf[i * 4 + 2] = (uint8_t)((p >> 8) & 0xffu);
        buf[i * 4 + 3] = (uint8_t)(p & 0xffu);
    }
    *len_out = len;
    return buf;
}

/*
 * Wine's explorer.exe creates an untitled, icon-property-less XEmbed window while the actual
 * Windows application (e.g. a launcher) maps a sibling top-level window under the same parent
 * process (pv-adverb / wineserver) or WM_CLASS with _NET_WM_NAME and _NET_WM_ICON.
 */
static void find_sibling_metadata(State *st, xcb_window_t icon_win, uint32_t icon_pid,
                                  const char *icon_class, char **title_out,
                                  uint32_t **px_out, uint32_t *w_out, uint32_t *h_out) {
    xcb_query_tree_reply_t *tree = xcb_query_tree_reply(st->conn, xcb_query_tree(st->conn, st->root), NULL);
    if (!tree)
        return;

    int n = xcb_query_tree_children_length(tree);
    xcb_window_t *kids = xcb_query_tree_children(tree);
    uint32_t icon_ppid = proc_ppid(icon_pid);
    gboolean icon_is_explorer = proc_is_explorer(icon_pid);

    int best_rank = 0;
    char *best_title = NULL;
    uint32_t *best_px = NULL;
    uint32_t best_w = 0, best_h = 0;

    for (int i = 0; i < n; i++) {
        xcb_window_t w = kids[i];
        if (w == icon_win || w == st->selection_win || w == st->container_win)
            continue;

        xcb_get_window_attributes_reply_t *wa =
            xcb_get_window_attributes_reply(st->conn, xcb_get_window_attributes(st->conn, w), NULL);
        if (!wa)
            continue;
        gboolean viewable = (wa->map_state == XCB_MAP_STATE_VIEWABLE);
        free(wa);
        if (!viewable)
            continue;

        uint32_t pid = window_client_pid(st, w);
        if (pid > 0 && proc_is_explorer(pid))
            continue;

        int rank = 0;
        if (icon_pid > 0 && pid == icon_pid) {
            rank = 3;
        } else if (icon_ppid > 1 && pid > 0 && proc_ppid(pid) == icon_ppid) {
            rank = 2;
        } else if (icon_is_explorer && icon_class && *icon_class) {
            char *ci = NULL, *cc = NULL;
            read_wm_class(st->conn, w, &ci, &cc);
            if ((ci && g_ascii_strcasecmp(ci, icon_class) == 0) ||
                (cc && g_ascii_strcasecmp(cc, icon_class) == 0)) {
                rank = 1;
            }
            g_free(ci);
            g_free(cc);
        }
        if (rank == 0)
            continue;

        char *wt = read_window_title(st, w);
        if (!wt)
            continue;

        uint32_t pw = 0, ph = 0;
        uint32_t *px = read_net_wm_icon(st, w, &pw, &ph);
        int eff_rank = rank * 10 + (px ? 5 : 0);
        if (eff_rank > best_rank) {
            best_rank = eff_rank;
            g_free(best_title);
            best_title = wt;
            g_free(best_px);
            best_px = px;
            best_w = pw;
            best_h = ph;
        } else {
            g_free(wt);
            g_free(px);
        }
    }
    free(tree);

    if (title_out && !*title_out && best_title) {
        *title_out = best_title;
        best_title = NULL;
    }
    if (px_out && !*px_out && best_px) {
        *px_out = best_px;
        *w_out = best_w;
        *h_out = best_h;
        best_px = NULL;
    }
    g_free(best_title);
    g_free(best_px);
}

static void emit_sni_signal(TrayIcon *ic, const char *sig, GVariant *params) {
    if (!ic->bus || g_dbus_connection_is_closed(ic->bus)) {
        if (params)
            g_variant_unref(params);
        return;
    }
    g_dbus_connection_emit_signal(ic->bus, NULL, ITEM_PATH, ITEM_IFACE, sig, params, NULL);
}

static void refresh_icon_metadata(State *st, TrayIcon *ic, gboolean emit_signals) {
    char *title = read_window_title(st, ic->win);
    char *wm_inst = NULL, *wm_cls = NULL;
    read_wm_class(st->conn, ic->win, &wm_inst, &wm_cls);
    const char *cls_ref = (wm_cls && *wm_cls) ? wm_cls : wm_inst;

    uint32_t pw = 0, ph = 0;
    uint32_t *px = read_net_wm_icon(st, ic->win, &pw, &ph);

    uint32_t pid = window_client_pid(st, ic->win);
    if (!title || !px) {
        find_sibling_metadata(st, ic->win, pid, cls_ref, &title, &px, &pw, &ph);
    }

    gboolean fallback_title = FALSE;
    if (!title) {
        if (cls_ref && !is_generic_wine_class(cls_ref)) {
            title = g_strdup(cls_ref);
        } else if (proc_is_explorer(pid)) {
            title = g_strdup("Windows app");
            fallback_title = TRUE;
        } else if (cls_ref && *cls_ref) {
            title = g_strdup(cls_ref);
            fallback_title = TRUE;
        } else {
            title = g_strdup_printf("Tray app 0x%x", ic->win);
            fallback_title = TRUE;
        }
    }

    ic->needs_sibling_refresh = (fallback_title || !px);

    gboolean title_changed = g_strcmp0(ic->title, title) != 0;
    if (title_changed) {
        g_free(ic->title);
        ic->title = title;
    } else {
        g_free(title);
    }

    gboolean icon_changed = FALSE;
    if (px && pw > 0 && ph > 0) {
        size_t be_len = 0;
        uint8_t *be = encode_argb_be(px, pw, ph, &be_len);
        gboolean same_px = (ic->pixmap_be && ic->pixmap_len == be_len &&
                            ic->pixmap_w == pw && ic->pixmap_h == ph &&
                            memcmp(ic->pixmap_be, be, be_len) == 0);
        if (!same_px) {
            ic->icon_gen++;
            char *new_png = write_icon_png(st, ic->win, ic->icon_gen, px, pw, ph);
            if (ic->png_path) {
                unlink(ic->png_path);
                g_free(ic->png_path);
            }
            ic->png_path = new_png;
            g_free(ic->icon_name);
            ic->icon_name = g_strdup(new_png ? new_png : "");
            g_free(ic->pixmap_be);
            ic->pixmap_be = be;
            ic->pixmap_w = pw;
            ic->pixmap_h = ph;
            ic->pixmap_len = be_len;
            icon_changed = TRUE;
        } else {
            g_free(be);
        }
        g_free(px);
    } else if (!ic->png_path) {
        char *fallback_icon = NULL;
        if (cls_ref && !is_generic_wine_class(cls_ref))
            fallback_icon = g_ascii_strdown(cls_ref, -1);
        else
            fallback_icon = g_strdup("");
        if (g_strcmp0(ic->icon_name, fallback_icon) != 0) {
            g_free(ic->icon_name);
            ic->icon_name = fallback_icon;
            icon_changed = TRUE;
        } else {
            g_free(fallback_icon);
        }
    }

    g_free(wm_inst);
    g_free(wm_cls);

    if (emit_signals) {
        if (title_changed) {
            emit_sni_signal(ic, "NewTitle", NULL);
            emit_sni_signal(ic, "NewToolTip", NULL);
        }
        if (icon_changed) {
            emit_sni_signal(ic, "NewIcon", NULL);
        }
    }
}

static gboolean on_delayed_refresh(gpointer data) {
    TrayIcon *ic = data;
    ic->refresh_source = 0;
    refresh_icon_metadata(&g_st, ic, TRUE);
    return G_SOURCE_REMOVE;
}

static void send_click_to_icon(State *st, xcb_window_t win, uint8_t button, int32_t x, int32_t y) {
    int16_t rx = (int16_t)x;
    int16_t ry = (int16_t)y;
    if (rx == 0 && ry == 0) {
        xcb_query_pointer_reply_t *ptr =
            xcb_query_pointer_reply(st->conn, xcb_query_pointer(st->conn, st->root), NULL);
        if (ptr) {
            rx = ptr->root_x;
            ry = ptr->root_y;
            free(ptr);
        }
        if (rx == 0 && ry == 0 && st->screen) {
            rx = (int16_t)(st->screen->width_in_pixels / 2);
            ry = (int16_t)(st->screen->height_in_pixels / 2);
        }
    }

    xcb_timestamp_t ts = current_x11_ts(st);
    uint16_t btn_mask = 0;
    if (button == 1)
        btn_mask = XCB_BUTTON_MASK_1;
    else if (button == 2)
        btn_mask = XCB_BUTTON_MASK_2;
    else if (button == 3)
        btn_mask = XCB_BUTTON_MASK_3;

    xcb_button_press_event_t press;
    memset(&press, 0, sizeof(press));
    press.response_type = XCB_BUTTON_PRESS;
    press.detail = button;
    press.time = ts;
    press.root = st->root;
    press.event = win;
    press.child = XCB_NONE;
    press.root_x = rx;
    press.root_y = ry;
    press.event_x = ICON_BOX_SIZE / 2;
    press.event_y = ICON_BOX_SIZE / 2;
    press.state = 0;
    press.same_screen = 1;

    xcb_send_event(st->conn, 0, win, XCB_EVENT_MASK_BUTTON_PRESS, (const char *)&press);

    xcb_button_release_event_t rel;
    memset(&rel, 0, sizeof(rel));
    rel.response_type = XCB_BUTTON_RELEASE;
    rel.detail = button;
    rel.time = ts + 1;
    rel.root = st->root;
    rel.event = win;
    rel.child = XCB_NONE;
    rel.root_x = rx;
    rel.root_y = ry;
    rel.event_x = ICON_BOX_SIZE / 2;
    rel.event_y = ICON_BOX_SIZE / 2;
    rel.state = btn_mask;
    rel.same_screen = 1;

    xcb_send_event(st->conn, 0, win, XCB_EVENT_MASK_BUTTON_RELEASE, (const char *)&rel);
    xcb_flush(st->conn);
}

static void sni_method_call(GDBusConnection *conn, const char *sender, const char *path,
                            const char *iface, const char *method, GVariant *params,
                            GDBusMethodInvocation *inv, gpointer user_data) {
    (void)conn;
    (void)sender;
    (void)path;
    (void)iface;
    TrayIcon *ic = user_data;

    if (strcmp(method, "Activate") == 0) {
        gint32 x = 0, y = 0;
        g_variant_get(params, "(ii)", &x, &y);
        send_click_to_icon(&g_st, ic->win, 1, x, y);
        g_dbus_method_invocation_return_value(inv, NULL);
    } else if (strcmp(method, "SecondaryActivate") == 0) {
        gint32 x = 0, y = 0;
        g_variant_get(params, "(ii)", &x, &y);
        send_click_to_icon(&g_st, ic->win, 2, x, y);
        g_dbus_method_invocation_return_value(inv, NULL);
    } else if (strcmp(method, "ContextMenu") == 0) {
        gint32 x = 0, y = 0;
        g_variant_get(params, "(ii)", &x, &y);
        send_click_to_icon(&g_st, ic->win, 3, x, y);
        g_dbus_method_invocation_return_value(inv, NULL);
    } else if (strcmp(method, "Scroll") == 0) {
        gint32 delta = 0;
        const char *orient = NULL;
        g_variant_get(params, "(i&s)", &delta, &orient);
        if (delta != 0) {
            uint8_t btn;
            if (orient && g_ascii_strcasecmp(orient, "horizontal") == 0)
                btn = delta > 0 ? 7 : 6;
            else
                btn = delta > 0 ? 4 : 5;
            send_click_to_icon(&g_st, ic->win, btn, 0, 0);
        }
        g_dbus_method_invocation_return_value(inv, NULL);
    } else {
        g_dbus_method_invocation_return_error(inv, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_METHOD,
                                              "Unknown method %s", method);
    }
}

static GVariant *build_pixmap_variant(const TrayIcon *ic) {
    GVariantBuilder b;
    g_variant_builder_init(&b, G_VARIANT_TYPE("a(iiay)"));
    if (ic && ic->pixmap_be && ic->pixmap_w > 0 && ic->pixmap_h > 0) {
        GVariant *bytes = g_variant_new_fixed_array(G_VARIANT_TYPE_BYTE, ic->pixmap_be,
                                                    ic->pixmap_len, 1);
        g_variant_builder_add(&b, "(ii@ay)", (gint32)ic->pixmap_w, (gint32)ic->pixmap_h, bytes);
    }
    return g_variant_builder_end(&b);
}

static GVariant *sni_get_property(GDBusConnection *conn, const char *sender, const char *path,
                                  const char *iface, const char *prop, GError **error,
                                  gpointer user_data) {
    (void)conn;
    (void)sender;
    (void)path;
    (void)iface;
    (void)error;
    TrayIcon *ic = user_data;

    if (strcmp(prop, "Category") == 0)
        return g_variant_new_string("ApplicationStatus");
    if (strcmp(prop, "Id") == 0)
        return g_variant_new_string(ic->id ? ic->id : "");
    if (strcmp(prop, "Title") == 0)
        return g_variant_new_string(ic->title ? ic->title : "");
    if (strcmp(prop, "Status") == 0)
        return g_variant_new_string(ic->status ? ic->status : "Active");
    if (strcmp(prop, "WindowId") == 0)
        return g_variant_new_uint32((guint32)ic->win);
    if (strcmp(prop, "IconName") == 0)
        return g_variant_new_string(ic->icon_name ? ic->icon_name : "");
    if (strcmp(prop, "IconPixmap") == 0)
        return build_pixmap_variant(ic);
    if (strcmp(prop, "OverlayIconName") == 0 ||
        strcmp(prop, "AttentionIconName") == 0 ||
        strcmp(prop, "IconThemePath") == 0)
        return g_variant_new_string("");
    if (strcmp(prop, "OverlayIconPixmap") == 0 ||
        strcmp(prop, "AttentionIconPixmap") == 0)
        return build_pixmap_variant(NULL);
    if (strcmp(prop, "ItemIsMenu") == 0)
        return g_variant_new_boolean(FALSE);
    if (strcmp(prop, "ToolTip") == 0) {
        GVariant *empty_px = build_pixmap_variant(NULL);
        return g_variant_new("(s@a(iiay)ss)", "", empty_px, ic->title ? ic->title : "", "");
    }
    return NULL;
}

static const GDBusInterfaceVTable SNI_VTABLE = {
    .method_call = sni_method_call,
    .get_property = sni_get_property,
    .set_property = NULL,
};

static void register_icon_with_watcher(TrayIcon *ic) {
    if (!ic->bus || g_dbus_connection_is_closed(ic->bus))
        return;
    g_dbus_connection_call(ic->bus, WATCHER_NAME, WATCHER_PATH, WATCHER_NAME,
                           "RegisterStatusNotifierItem", g_variant_new("(s)", ITEM_PATH),
                           NULL, G_DBUS_CALL_FLAGS_NONE, 2000, NULL, NULL, NULL);
}

static void tray_icon_free(TrayIcon *ic) {
    if (!ic)
        return;
    if (ic->refresh_source)
        g_source_remove(ic->refresh_source);
    if (ic->bus) {
        if (ic->reg_id)
            g_dbus_connection_unregister_object(ic->bus, ic->reg_id);
        g_dbus_connection_close_sync(ic->bus, NULL, NULL);
        g_object_unref(ic->bus);
    }
    if (ic->png_path)
        unlink(ic->png_path);
    g_free(ic->id);
    g_free(ic->title);
    g_free(ic->status);
    g_free(ic->icon_name);
    g_free(ic->png_path);
    g_free(ic->pixmap_be);
    g_free(ic);
}

static void undock_icon(State *st, xcb_window_t win, gboolean reparent_back) {
    TrayIcon *ic = g_hash_table_lookup(st->icons, GUINT_TO_POINTER(win));
    if (!ic)
        return;
    g_hash_table_steal(st->icons, GUINT_TO_POINTER(win));
    if (reparent_back && st->conn && !xcb_connection_has_error(st->conn)) {
        xcb_unmap_window(st->conn, win);
        xcb_reparent_window(st->conn, win, st->root, 0, 0);
        xcb_change_save_set(st->conn, XCB_SET_MODE_DELETE, win);
        xcb_flush(st->conn);
    }
    tray_icon_free(ic);
}

static void dock_icon(State *st, xcb_window_t win) {
    if (win == XCB_NONE || win == st->root || win == st->selection_win || win == st->container_win)
        return;
    if (g_hash_table_contains(st->icons, GUINT_TO_POINTER(win)))
        return;

    /* Verify window still exists before touching it. */
    xcb_get_window_attributes_reply_t *wa =
        xcb_get_window_attributes_reply(st->conn, xcb_get_window_attributes(st->conn, win), NULL);
    if (!wa)
        return;
    free(wa);

    /* Read initial _XEMBED_INFO before mapping so hidden icons stay Passive/unmapped. */
    gboolean want_mapped = TRUE;
    if (st->atom_xembed_info != XCB_ATOM_NONE) {
        xcb_get_property_reply_t *xr = xcb_get_property_reply(
            st->conn,
            xcb_get_property(st->conn, 0, win, st->atom_xembed_info, st->atom_xembed_info, 0, 2),
            NULL);
        if (xr) {
            if (xr->format == 32 && xcb_get_property_value_length(xr) >= 8) {
                const uint32_t *v = (const uint32_t *)xcb_get_property_value(xr);
                want_mapped = (v[1] & XEMBED_MAPPED) != 0;
            }
            free(xr);
        }
    }

    /* Open private D-Bus connection and export SNI BEFORE reparenting the X11 window
     * so D-Bus failures never leave an orphaned window inside container_win. */
    TrayIcon *ic = g_new0(TrayIcon, 1);
    ic->win = win;
    ic->id = g_strdup_printf("xembed-0x%x", win);
    ic->status = g_strdup(want_mapped ? "Active" : "Passive");
    ic->icon_name = g_strdup("");

    refresh_icon_metadata(st, ic, FALSE);

    GError *err = NULL;
    ic->bus = g_dbus_connection_new_for_address_sync(
        st->bus_addr,
        G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT | G_DBUS_CONNECTION_FLAGS_MESSAGE_BUS_CONNECTION,
        NULL, NULL, &err);
    if (!ic->bus) {
        g_printerr("infynitae-xembed-tray: private D-Bus connection failed for 0x%x: %s\n",
                   win, err ? err->message : "unknown");
        g_clear_error(&err);
        tray_icon_free(ic);
        return;
    }
    g_dbus_connection_set_exit_on_close(ic->bus, FALSE);

    ic->reg_id = g_dbus_connection_register_object(
        ic->bus, ITEM_PATH, st->sni_node->interfaces[0], &SNI_VTABLE, ic, NULL, &err);
    if (ic->reg_id == 0) {
        g_printerr("infynitae-xembed-tray: failed to export SNI for 0x%x: %s\n",
                   win, err ? err->message : "unknown");
        g_clear_error(&err);
        tray_icon_free(ic);
        return;
    }

    uint32_t mask = XCB_EVENT_MASK_STRUCTURE_NOTIFY | XCB_EVENT_MASK_PROPERTY_CHANGE;
    xcb_change_window_attributes(st->conn, win, XCB_CW_EVENT_MASK, &mask);
    xcb_change_save_set(st->conn, XCB_SET_MODE_INSERT, win);
    xcb_generic_error_t *rep_err = xcb_request_check(
        st->conn, xcb_reparent_window_checked(st->conn, win, st->container_win, 0, 0));
    if (rep_err) {
        /* Window was destroyed between attribute check and reparent. */
        free(rep_err);
        xcb_change_save_set(st->conn, XCB_SET_MODE_DELETE, win);
        xcb_flush(st->conn);
        tray_icon_free(ic);
        return;
    }

    uint32_t cfg[] = { ICON_BOX_SIZE, ICON_BOX_SIZE, 0 };
    xcb_configure_window(st->conn, win,
                         XCB_CONFIG_WINDOW_WIDTH | XCB_CONFIG_WINDOW_HEIGHT | XCB_CONFIG_WINDOW_BORDER_WIDTH,
                         cfg);
    if (want_mapped)
        xcb_map_window(st->conn, win);
    else
        xcb_unmap_window(st->conn, win);

    /* Notify the client that it is embedded per the XEmbed specification. */
    xcb_client_message_event_t embed;
    memset(&embed, 0, sizeof(embed));
    embed.response_type = XCB_CLIENT_MESSAGE;
    embed.format = 32;
    embed.window = win;
    embed.type = st->atom_xembed;
    embed.data.data32[0] = current_x11_ts(st);
    embed.data.data32[1] = XEMBED_EMBEDDED_NOTIFY;
    embed.data.data32[2] = 0;
    embed.data.data32[3] = st->container_win;
    embed.data.data32[4] = XEMBED_VERSION;
    xcb_send_event(st->conn, 0, win, XCB_EVENT_MASK_NO_EVENT, (const char *)&embed);
    xcb_flush(st->conn);

    g_hash_table_insert(st->icons, GUINT_TO_POINTER(win), ic);
    register_icon_with_watcher(ic);

    if (ic->needs_sibling_refresh) {
        /* Wine often docks the tray icon just before its main window maps and sets _NET_WM_ICON. */
        ic->refresh_source = g_timeout_add(800, on_delayed_refresh, ic);
    }
}

static void handle_xembed_info(State *st, TrayIcon *ic) {
    if (st->atom_xembed_info == XCB_ATOM_NONE)
        return;
    xcb_get_property_reply_t *r = xcb_get_property_reply(
        st->conn, xcb_get_property(st->conn, 0, ic->win, st->atom_xembed_info, st->atom_xembed_info, 0, 2),
        NULL);
    if (!r)
        return;
    if (r->format == 32 && xcb_get_property_value_length(r) >= 8) {
        const uint32_t *v = (const uint32_t *)xcb_get_property_value(r);
        const char *next = (v[1] & XEMBED_MAPPED) ? "Active" : "Passive";
        if (g_strcmp0(ic->status, next) != 0) {
            g_free(ic->status);
            ic->status = g_strdup(next);
            emit_sni_signal(ic, "NewStatus", g_variant_new("(s)", ic->status));
        }
        if (v[1] & XEMBED_MAPPED)
            xcb_map_window(st->conn, ic->win);
        else
            xcb_unmap_window(st->conn, ic->win);
        xcb_flush(st->conn);
    }
    free(r);
}

static void handle_x11_event(State *st, xcb_generic_event_t *ev) {
    uint8_t kind = ev->response_type & 0x7f;
    switch (kind) {
    case XCB_CLIENT_MESSAGE: {
        xcb_client_message_event_t *cm = (xcb_client_message_event_t *)ev;
        if (cm->window == st->selection_win && cm->type == st->atom_tray_opcode && cm->format == 32) {
            note_server_timestamp(st, cm->data.data32[0]);
            if (cm->data.data32[1] == SYSTEM_TRAY_REQUEST_DOCK) {
                dock_icon(st, (xcb_window_t)cm->data.data32[2]);
            }
        }
        break;
    }
    case XCB_SELECTION_CLEAR: {
        xcb_selection_clear_event_t *sc = (xcb_selection_clear_event_t *)ev;
        if (sc->selection == st->atom_tray_sel) {
            /* Another system tray manager took over: step aside cleanly. */
            st->exit_code = 0;
            g_main_loop_quit(st->loop);
        }
        break;
    }
    case XCB_DESTROY_NOTIFY: {
        xcb_destroy_notify_event_t *dn = (xcb_destroy_notify_event_t *)ev;
        undock_icon(st, dn->window, FALSE);
        break;
    }
    case XCB_REPARENT_NOTIFY: {
        xcb_reparent_notify_event_t *rn = (xcb_reparent_notify_event_t *)ev;
        TrayIcon *ic = g_hash_table_lookup(st->icons, GUINT_TO_POINTER(rn->window));
        if (ic && rn->parent != st->container_win) {
            undock_icon(st, rn->window, FALSE);
        }
        break;
    }
    case XCB_MAP_NOTIFY: {
        xcb_map_notify_event_t *mn = (xcb_map_notify_event_t *)ev;
        TrayIcon *ic = g_hash_table_lookup(st->icons, GUINT_TO_POINTER(mn->window));
        if (ic) {
            ic->ready = TRUE;
            if (g_strcmp0(ic->status, "Active") != 0) {
                g_free(ic->status);
                ic->status = g_strdup("Active");
                emit_sni_signal(ic, "NewStatus", g_variant_new("(s)", ic->status));
            }
        }
        break;
    }
    case XCB_UNMAP_NOTIFY: {
        xcb_unmap_notify_event_t *un = (xcb_unmap_notify_event_t *)ev;
        TrayIcon *ic = g_hash_table_lookup(st->icons, GUINT_TO_POINTER(un->window));
        if (ic && ic->ready && g_strcmp0(ic->status, "Passive") != 0) {
            g_free(ic->status);
            ic->status = g_strdup("Passive");
            emit_sni_signal(ic, "NewStatus", g_variant_new("(s)", ic->status));
        }
        break;
    }
    case XCB_PROPERTY_NOTIFY: {
        xcb_property_notify_event_t *pn = (xcb_property_notify_event_t *)ev;
        note_server_timestamp(st, pn->time);
        TrayIcon *ic = g_hash_table_lookup(st->icons, GUINT_TO_POINTER(pn->window));
        if (!ic)
            break;
        if (pn->atom == st->atom_xembed_info) {
            handle_xembed_info(st, ic);
        } else if (pn->atom == st->atom_net_wm_name || pn->atom == XCB_ATOM_WM_NAME ||
                   pn->atom == XCB_ATOM_WM_CLASS || pn->atom == st->atom_net_wm_icon) {
            refresh_icon_metadata(st, ic, TRUE);
        }
        break;
    }
    default:
        break;
    }
}

typedef struct {
    GSource base;
    State *st;
    gpointer fd_tag;
} X11Source;

static gboolean x11_source_prepare(GSource *src, gint *timeout) {
    X11Source *xs = (X11Source *)src;
    *timeout = -1;
    if (!xs->st->pending_ev)
        xs->st->pending_ev = xcb_poll_for_queued_event(xs->st->conn);
    return xs->st->pending_ev != NULL || xcb_connection_has_error(xs->st->conn);
}

static gboolean x11_source_check(GSource *src) {
    X11Source *xs = (X11Source *)src;
    GIOCondition revents = g_source_query_unix_fd(src, xs->fd_tag);
    if (revents & (G_IO_IN | G_IO_HUP | G_IO_ERR))
        return TRUE;
    if (!xs->st->pending_ev)
        xs->st->pending_ev = xcb_poll_for_queued_event(xs->st->conn);
    return xs->st->pending_ev != NULL || xcb_connection_has_error(xs->st->conn);
}

static gboolean x11_source_dispatch(GSource *src, GSourceFunc cb, gpointer data) {
    (void)cb;
    (void)data;
    X11Source *xs = (X11Source *)src;
    State *st = xs->st;
    GIOCondition revents = g_source_query_unix_fd(src, xs->fd_tag);

    if (st->pending_ev) {
        xcb_generic_event_t *ev = st->pending_ev;
        st->pending_ev = NULL;
        handle_x11_event(st, ev);
        free(ev);
    }
    xcb_generic_event_t *ev;
    while ((ev = xcb_poll_for_event(st->conn)) != NULL) {
        handle_x11_event(st, ev);
        free(ev);
    }
    if ((revents & (G_IO_HUP | G_IO_ERR)) || xcb_connection_has_error(st->conn)) {
        st->exit_code = 1;
        g_main_loop_quit(st->loop);
        return G_SOURCE_REMOVE;
    }
    return G_SOURCE_CONTINUE;
}

static GSourceFuncs X11_SOURCE_FUNCS = {
    .prepare = x11_source_prepare,
    .check = x11_source_check,
    .dispatch = x11_source_dispatch,
    .finalize = NULL,
};

static void on_watcher_owner_changed(GDBusConnection *conn, const char *sender, const char *path,
                                     const char *iface, const char *signal, GVariant *params,
                                     gpointer data) {
    (void)conn;
    (void)sender;
    (void)path;
    (void)iface;
    (void)signal;
    State *st = data;
    const char *name = NULL, *old_owner = NULL, *new_owner = NULL;
    g_variant_get(params, "(&s&s&s)", &name, &old_owner, &new_owner);
    if (g_strcmp0(name, WATCHER_NAME) != 0 || !new_owner || !*new_owner)
        return;

    GHashTableIter it;
    gpointer key, val;
    g_hash_table_iter_init(&it, st->icons);
    while (g_hash_table_iter_next(&it, &key, &val)) {
        register_icon_with_watcher((TrayIcon *)val);
    }
}

static gboolean on_signal(gpointer data) {
    State *st = data;
    st->exit_code = 0;
    g_main_loop_quit(st->loop);
    return G_SOURCE_REMOVE;
}

static void cleanup_all_icons(State *st) {
    if (!st->icons)
        return;
    GList *keys = g_hash_table_get_keys(st->icons);
    for (GList *l = keys; l; l = l->next) {
        undock_icon(st, (xcb_window_t)GPOINTER_TO_UINT(l->data), TRUE);
    }
    g_list_free(keys);
    g_hash_table_destroy(st->icons);
    st->icons = NULL;
}

int main(void) {
    prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);

    const char *disp = g_getenv("DISPLAY");
    if (!disp || !*disp)
        return 0;

    g_st.conn = xcb_connect(NULL, &g_st.screen_num);
    if (xcb_connection_has_error(g_st.conn)) {
        g_printerr("infynitae-xembed-tray: cannot open X display %s\n", disp);
        xcb_disconnect(g_st.conn);
        return 1;
    }

    const xcb_setup_t *setup = xcb_get_setup(g_st.conn);
    xcb_screen_iterator_t si = xcb_setup_roots_iterator(setup);
    for (int i = 0; i < g_st.screen_num && si.rem; i++)
        xcb_screen_next(&si);
    if (!si.rem) {
        xcb_disconnect(g_st.conn);
        return 1;
    }
    g_st.screen = si.data;
    g_st.root = g_st.screen->root;

    /* Probe X-Resource 1.2 for authentic client PIDs; fall back to _NET_WM_PID when absent. */
    xcb_res_query_version_reply_t *xr =
        xcb_res_query_version_reply(g_st.conn, xcb_res_query_version(g_st.conn, 1, 2), NULL);
    if (xr) {
        g_st.has_xres = (xr->server_major > 1 || (xr->server_major == 1 && xr->server_minor >= 2));
        free(xr);
    }

    char sel_name[64];
    snprintf(sel_name, sizeof(sel_name), "_NET_SYSTEM_TRAY_S%d", g_st.screen_num);
    g_st.atom_tray_sel = intern_atom(g_st.conn, sel_name);
    g_st.atom_tray_opcode = intern_atom(g_st.conn, "_NET_SYSTEM_TRAY_OPCODE");
    g_st.atom_tray_orient = intern_atom(g_st.conn, "_NET_SYSTEM_TRAY_ORIENTATION");
    g_st.atom_tray_visual = intern_atom(g_st.conn, "_NET_SYSTEM_TRAY_VISUAL");
    g_st.atom_manager = intern_atom(g_st.conn, "MANAGER");
    g_st.atom_xembed = intern_atom(g_st.conn, "_XEMBED");
    g_st.atom_xembed_info = intern_atom(g_st.conn, "_XEMBED_INFO");
    g_st.atom_net_wm_name = intern_atom(g_st.conn, "_NET_WM_NAME");
    g_st.atom_utf8_string = intern_atom(g_st.conn, "UTF8_STRING");
    g_st.atom_net_wm_icon = intern_atom(g_st.conn, "_NET_WM_ICON");
    g_st.atom_net_wm_pid = intern_atom(g_st.conn, "_NET_WM_PID");
    g_st.atom_wm_state = intern_atom(g_st.conn, "WM_STATE");

    /* Never displace an existing X11 system tray manager. */
    xcb_get_selection_owner_reply_t *existing =
        xcb_get_selection_owner_reply(g_st.conn, xcb_get_selection_owner(g_st.conn, g_st.atom_tray_sel), NULL);
    if (existing) {
        xcb_window_t owner = existing->owner;
        free(existing);
        if (owner != XCB_NONE) {
            xcb_disconnect(g_st.conn);
            return 0;
        }
    }

    GError *err = NULL;
    g_st.bus_addr = g_dbus_address_get_for_bus_sync(G_BUS_TYPE_SESSION, NULL, &err);
    if (!g_st.bus_addr) {
        g_printerr("infynitae-xembed-tray: no session bus: %s\n", err ? err->message : "unknown");
        g_clear_error(&err);
        xcb_disconnect(g_st.conn);
        return 1;
    }

    g_st.ctrl_bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &err);
    if (!g_st.ctrl_bus) {
        g_printerr("infynitae-xembed-tray: cannot connect to session bus: %s\n",
                   err ? err->message : "unknown");
        g_clear_error(&err);
        g_free(g_st.bus_addr);
        xcb_disconnect(g_st.conn);
        return 1;
    }
    g_dbus_connection_set_exit_on_close(g_st.ctrl_bus, FALSE);

    g_st.sni_node = g_dbus_node_info_new_for_xml(SNI_XML, &err);
    if (!g_st.sni_node) {
        g_printerr("infynitae-xembed-tray: SNI XML error: %s\n", err ? err->message : "unknown");
        g_clear_error(&err);
        g_object_unref(g_st.ctrl_bus);
        g_free(g_st.bus_addr);
        xcb_disconnect(g_st.conn);
        return 1;
    }

    g_st.icon_dir = g_build_filename(g_get_user_runtime_dir(), "infynitae", "xembed-tray", NULL);
    /* Sweep stale icon-*.png files left behind by an unclean crash. */
    GDir *old_dir = g_dir_open(g_st.icon_dir, 0, NULL);
    if (old_dir) {
        const char *name;
        while ((name = g_dir_read_name(old_dir)) != NULL) {
            if (g_str_has_prefix(name, "icon-") && g_str_has_suffix(name, ".png")) {
                char *stale = g_build_filename(g_st.icon_dir, name, NULL);
                unlink(stale);
                g_free(stale);
            }
        }
        g_dir_close(old_dir);
    }
    g_st.icons = g_hash_table_new(g_direct_hash, g_direct_equal);

    /* Unmapped 1x1 window owning _NET_SYSTEM_TRAY_S<n>. */
    g_st.selection_win = xcb_generate_id(g_st.conn);
    uint32_t sel_mask = XCB_EVENT_MASK_PROPERTY_CHANGE | XCB_EVENT_MASK_STRUCTURE_NOTIFY;
    xcb_create_window(g_st.conn, XCB_COPY_FROM_PARENT, g_st.selection_win, g_st.root,
                      0, 0, 1, 1, 0, XCB_WINDOW_CLASS_INPUT_OUTPUT, g_st.screen->root_visual,
                      XCB_CW_EVENT_MASK, &sel_mask);

    uint32_t orient = 0; /* horizontal */
    xcb_change_property(g_st.conn, XCB_PROP_MODE_REPLACE, g_st.selection_win,
                        g_st.atom_tray_orient, XCB_ATOM_CARDINAL, 32, 1, &orient);
    xcb_visualid_t vis = find_argb32_visual(g_st.screen);
    xcb_change_property(g_st.conn, XCB_PROP_MODE_REPLACE, g_st.selection_win,
                        g_st.atom_tray_visual, XCB_ATOM_VISUALID, 32, 1, &vis);

    /* Unmapped container window: keeps docked icons off the root tree without mapping a Wayland surface. */
    g_st.container_win = xcb_generate_id(g_st.conn);
    uint32_t cont_vals[2] = { 1, XCB_EVENT_MASK_SUBSTRUCTURE_NOTIFY };
    xcb_create_window(g_st.conn, XCB_COPY_FROM_PARENT, g_st.container_win, g_st.root,
                      0, 0, ICON_BOX_SIZE, ICON_BOX_SIZE, 0, XCB_WINDOW_CLASS_INPUT_OUTPUT,
                      g_st.screen->root_visual,
                      XCB_CW_OVERRIDE_REDIRECT | XCB_CW_EVENT_MASK, cont_vals);

    xcb_timestamp_t ts = fetch_initial_timestamp(&g_st);
    xcb_set_selection_owner(g_st.conn, g_st.selection_win, g_st.atom_tray_sel, ts);
    xcb_flush(g_st.conn);

    xcb_get_selection_owner_reply_t *chk =
        xcb_get_selection_owner_reply(g_st.conn, xcb_get_selection_owner(g_st.conn, g_st.atom_tray_sel), NULL);
    gboolean acquired = (chk && chk->owner == g_st.selection_win);
    free(chk);
    if (!acquired) {
        g_hash_table_destroy(g_st.icons);
        g_dbus_node_info_unref(g_st.sni_node);
        g_object_unref(g_st.ctrl_bus);
        g_free(g_st.bus_addr);
        g_free(g_st.icon_dir);
        xcb_disconnect(g_st.conn);
        return 0;
    }

    /* Announce tray manager availability on root per ICCCM / System Tray spec. */
    xcb_client_message_event_t mgr;
    memset(&mgr, 0, sizeof(mgr));
    mgr.response_type = XCB_CLIENT_MESSAGE;
    mgr.format = 32;
    mgr.window = g_st.root;
    mgr.type = g_st.atom_manager;
    mgr.data.data32[0] = ts;
    mgr.data.data32[1] = g_st.atom_tray_sel;
    mgr.data.data32[2] = g_st.selection_win;
    xcb_send_event(g_st.conn, 0, g_st.root, XCB_EVENT_MASK_STRUCTURE_NOTIFY, (const char *)&mgr);
    xcb_flush(g_st.conn);

    guint sub_id = g_dbus_connection_signal_subscribe(
        g_st.ctrl_bus, "org.freedesktop.DBus", "org.freedesktop.DBus", "NameOwnerChanged",
        "/org/freedesktop/DBus", WATCHER_NAME, G_DBUS_SIGNAL_FLAGS_NONE,
        on_watcher_owner_changed, &g_st, NULL);

    g_st.loop = g_main_loop_new(NULL, FALSE);
    X11Source *xs = (X11Source *)g_source_new(&X11_SOURCE_FUNCS, sizeof(X11Source));
    xs->st = &g_st;
    xs->fd_tag = g_source_add_unix_fd(&xs->base, xcb_get_file_descriptor(g_st.conn),
                                      G_IO_IN | G_IO_HUP | G_IO_ERR);
    g_source_attach(&xs->base, NULL);
    g_source_unref(&xs->base);
    g_unix_signal_add(SIGINT, on_signal, &g_st);
    g_unix_signal_add(SIGTERM, on_signal, &g_st);

    g_main_loop_run(g_st.loop);

    g_dbus_connection_signal_unsubscribe(g_st.ctrl_bus, sub_id);
    free(g_st.pending_ev);
    g_st.pending_ev = NULL;
    cleanup_all_icons(&g_st);

    if (!xcb_connection_has_error(g_st.conn)) {
        xcb_set_selection_owner(g_st.conn, XCB_NONE, g_st.atom_tray_sel, XCB_CURRENT_TIME);
        xcb_destroy_window(g_st.conn, g_st.container_win);
        xcb_destroy_window(g_st.conn, g_st.selection_win);
        xcb_flush(g_st.conn);
    }

    g_main_loop_unref(g_st.loop);
    g_dbus_node_info_unref(g_st.sni_node);
    g_object_unref(g_st.ctrl_bus);
    g_free(g_st.bus_addr);
    g_free(g_st.icon_dir);
    xcb_disconnect(g_st.conn);
    return g_st.exit_code;
}
