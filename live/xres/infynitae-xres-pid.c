/*
 * infynitae-xres-pid WINDOW... - the process that owns each X11 window, as the X server knows it
 *
 * Every X11 app reaches the compositor through xwayland-satellite's one Wayland connection, so
 * the compositor cannot see an X11 window's process. The X server can: X-Resource 1.2's
 * QueryClientIds gives the process id of the connection that created a window, which the server
 * read from the socket itself (SO_PEERCRED), so an app cannot lie about it the way it can with
 * _NET_WM_PID. Used by infynitae-xkill (Super+Shift+Delete on an X11 window).
 *
 * Prints "WINDOW PID" for each window given (as given, e.g. 0x1a00003), "WINDOW -" when the
 * server knows no process for it (no such window, a client over the network).
 * With "--match APP TITLE", walks the X11 window tree via libxcb and prints "0xWINDOW PID CLAIMED"
 * for each window whose WM_CLASS (instance or class, case-insensitive) matches APP and whose
 * _NET_WM_NAME (or WM_NAME) matches TITLE, avoiding external xprop/xwininfo dependencies.
 *   exit 0: answered   2: no X display, or its server has no X-Resource 1.2   1: wrong use
 */

#include <ctype.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <strings.h>
#include <sys/prctl.h>

#include <xcb/xcb.h>
#include <xcb/res.h>

/* the process of the client that created `window`, or 0 when the server knows none */
static uint32_t owner_pid(xcb_connection_t *c, uint32_t window)
{
    xcb_res_client_id_spec_t spec = {
        .client = window,
        .mask = XCB_RES_CLIENT_ID_MASK_LOCAL_CLIENT_PID,
    };
    xcb_res_query_client_ids_reply_t *reply =
        xcb_res_query_client_ids_reply(c, xcb_res_query_client_ids(c, 1, &spec), NULL);
    if (!reply)
        return 0;
    uint32_t pid = 0;
    for (xcb_res_client_id_value_iterator_t it = xcb_res_query_client_ids_ids_iterator(reply);
         it.rem; xcb_res_client_id_value_next(&it)) {
        if ((it.data->spec.mask & XCB_RES_CLIENT_ID_MASK_LOCAL_CLIENT_PID)
            && xcb_res_client_id_value_value_length(it.data) >= 1) {
            pid = xcb_res_client_id_value_value(it.data)[0];
            break;
        }
    }
    free(reply);
    return pid;
}

static xcb_atom_t intern_atom(xcb_connection_t *c, const char *name)
{
    xcb_intern_atom_reply_t *r = xcb_intern_atom_reply(
        c, xcb_intern_atom(c, 0, (uint16_t)strlen(name), name), NULL);
    if (!r)
        return XCB_ATOM_NONE;
    xcb_atom_t atom = r->atom;
    free(r);
    return atom;
}

static int prop_matches_class(xcb_connection_t *c, xcb_window_t w, const char *want_app)
{
    xcb_get_property_reply_t *r = xcb_get_property_reply(
        c, xcb_get_property(c, 0, w, XCB_ATOM_WM_CLASS, XCB_ATOM_STRING, 0, 256), NULL);
    if (!r)
        return 0;
    int len = xcb_get_property_value_length(r);
    const char *val = (const char *)xcb_get_property_value(r);
    int matched = 0;
    if (len > 0 && val) {
        /* WM_CLASS is "instance\0class\0" */
        size_t pos = 0;
        for (int part = 0; part < 2 && pos < (size_t)len; part++) {
            size_t end = pos;
            while (end < (size_t)len && val[end] != '\0')
                end++;
            size_t plen = end - pos;
            if (plen == strlen(want_app) && strncasecmp(val + pos, want_app, plen) == 0) {
                matched = 1;
                break;
            }
            pos = end + 1;
        }
    }
    free(r);
    return matched;
}

static int prop_matches_title(xcb_connection_t *c, xcb_window_t w,
                              xcb_atom_t net_wm_name, xcb_atom_t utf8_string,
                              const char *want_title)
{
    size_t want_len = strlen(want_title);
    xcb_get_property_reply_t *r = NULL;
    if (net_wm_name != XCB_ATOM_NONE) {
        r = xcb_get_property_reply(
            c, xcb_get_property(c, 0, w, net_wm_name, utf8_string, 0, 1024), NULL);
        if (r && xcb_get_property_value_length(r) == 0) {
            free(r);
            r = NULL;
        }
    }
    if (!r) {
        r = xcb_get_property_reply(
            c, xcb_get_property(c, 0, w, XCB_ATOM_WM_NAME, XCB_GET_PROPERTY_TYPE_ANY, 0, 1024), NULL);
    }
    if (!r)
        return (want_len == 0);
    int len = xcb_get_property_value_length(r);
    const char *val = (const char *)xcb_get_property_value(r);
    int matched = (len >= 0 && (size_t)len == want_len && (want_len == 0 || memcmp(val, want_title, want_len) == 0));
    free(r);
    return matched;
}

static uint32_t prop_net_wm_pid(xcb_connection_t *c, xcb_window_t w, xcb_atom_t net_wm_pid)
{
    if (net_wm_pid == XCB_ATOM_NONE)
        return 0;
    xcb_get_property_reply_t *r = xcb_get_property_reply(
        c, xcb_get_property(c, 0, w, net_wm_pid, XCB_ATOM_CARDINAL, 0, 1), NULL);
    if (!r)
        return 0;
    uint32_t pid = 0;
    if (xcb_get_property_value_length(r) >= (int)sizeof(uint32_t))
        memcpy(&pid, xcb_get_property_value(r), sizeof(uint32_t));
    free(r);
    return pid;
}

static int match_windows(xcb_connection_t *c, const char *want_app, const char *want_title)
{
    xcb_atom_t net_wm_name = intern_atom(c, "_NET_WM_NAME");
    xcb_atom_t utf8_string = intern_atom(c, "UTF8_STRING");
    xcb_atom_t net_wm_pid = intern_atom(c, "_NET_WM_PID");

    enum { MAX_STACK = 16384 };
    xcb_window_t *stack = malloc(sizeof(xcb_window_t) * MAX_STACK);
    if (!stack)
        return 2;
    size_t top = 0;

    for (xcb_screen_iterator_t sit = xcb_setup_roots_iterator(xcb_get_setup(c));
         sit.rem; xcb_screen_next(&sit)) {
        if (top < MAX_STACK)
            stack[top++] = sit.data->root;
    }

    size_t visited = 0;
    while (top > 0 && visited < MAX_STACK) {
        xcb_window_t w = stack[--top];
        visited++;

        if (prop_matches_class(c, w, want_app)
            && prop_matches_title(c, w, net_wm_name, utf8_string, want_title)) {
            uint32_t pid = owner_pid(c, w);
            uint32_t claimed = prop_net_wm_pid(c, w, net_wm_pid);
            if (pid && claimed)
                printf("0x%x %u %u\n", w, pid, claimed);
            else if (pid)
                printf("0x%x %u -\n", w, pid);
            else if (claimed)
                printf("0x%x - %u\n", w, claimed);
            else
                printf("0x%x - -\n", w);
        }

        xcb_query_tree_reply_t *tree = xcb_query_tree_reply(c, xcb_query_tree(c, w), NULL);
        if (tree) {
            int n = xcb_query_tree_children_length(tree);
            const xcb_window_t *kids = xcb_query_tree_children(tree);
            for (int i = 0; i < n && top < MAX_STACK; i++)
                stack[top++] = kids[i];
            free(tree);
        }
    }
    free(stack);
    return 0;
}

int main(int argc, char **argv)
{
    prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
    if (argc < 2) {
        fprintf(stderr, "usage: infynitae-xres-pid WINDOW... | --match APP TITLE\n");
        return 1;
    }
    int is_match = (strcmp(argv[1], "--match") == 0);
    if (is_match && argc != 4) {
        fprintf(stderr, "usage: infynitae-xres-pid --match APP TITLE\n");
        return 1;
    }
    xcb_connection_t *c = xcb_connect(NULL, NULL);
    if (xcb_connection_has_error(c)) {
        fprintf(stderr, "infynitae-xres-pid: cannot open the X display\n");
        return 2;
    }
    const xcb_query_extension_reply_t *ext = xcb_get_extension_data(c, &xcb_res_id);
    xcb_res_query_version_reply_t *version = ext && ext->present
        ? xcb_res_query_version_reply(c, xcb_res_query_version(c, 1, 2), NULL)
        : NULL;
    int has_ids = version
        && (version->server_major > 1 || (version->server_major == 1 && version->server_minor >= 2));
    free(version);
    if (!has_ids) {
        fprintf(stderr, "infynitae-xres-pid: the X server has no X-Resource 1.2\n");
        xcb_disconnect(c);
        return 2;
    }
    if (is_match) {
        int rc = match_windows(c, argv[2], argv[3]);
        xcb_disconnect(c);
        return rc;
    }
    for (int i = 1; i < argc; i++) {
        char *end;
        unsigned long window = strtoul(argv[i], &end, 0);
        uint32_t pid = (*argv[i] && !*end && window <= UINT32_MAX) ? owner_pid(c, window) : 0;
        if (pid)
            printf("%s %u\n", argv[i], pid);
        else
            printf("%s -\n", argv[i]);
    }
    xcb_disconnect(c);
    return 0;
}
