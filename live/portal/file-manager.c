/*
 * org.freedesktop.FileManager1 D-Bus service for Infynitae's portal.
 *
 * Answers ShowFolders, ShowItems, and ShowItemProperties from apps (Firefox, Steam, Discord,
 * Chromium, etc.) by launching ~/.local/bin/infynitae-files directly without a shell:
 *   - ShowFolders:        infynitae-files <path>  (first URI), infynitae-files --tab <path> (rest)
 *   - ShowItems:          infynitae-files --select <path>
 *   - ShowItemProperties: infynitae-files --select <path>
 *
 * Only owns org.freedesktop.FileManager1 when ~/.local/bin/infynitae-files is executable and
 * ~/.config/infynitae/config does not configure another FILE_MANAGER. Never steals the bus name
 * if another file manager service already owns it (G_BUS_NAME_OWNER_FLAGS_NONE).
 */

#include "file-manager.h"
#include "screencast.h"

#include <ctype.h>
#include <gio/gio.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define FM_BUS_NAME "org.freedesktop.FileManager1"
#define FM_OBJ_PATH "/org/freedesktop/FileManager1"
#define FM_MAX_URIS 16

static const gchar fm_xml[] =
  "<node>"
  "  <interface name='org.freedesktop.FileManager1'>"
  "    <method name='ShowFolders'>"
  "      <arg type='as' name='URIs' direction='in'/>"
  "      <arg type='s' name='StartupId' direction='in'/>"
  "    </method>"
  "    <method name='ShowItems'>"
  "      <arg type='as' name='URIs' direction='in'/>"
  "      <arg type='s' name='StartupId' direction='in'/>"
  "    </method>"
  "    <method name='ShowItemProperties'>"
  "      <arg type='as' name='URIs' direction='in'/>"
  "      <arg type='s' name='StartupId' direction='in'/>"
  "    </method>"
  "  </interface>"
  "</node>";

static GDBusNodeInfo *fm_node_info = NULL;
static guint fm_owner_id = 0;
static guint fm_reg_id = 0;
static GDBusConnection *fm_conn = NULL;

static char *files_bin_path(void) {
    return g_build_filename(g_get_home_dir(), ".local", "bin", "infynitae-files", NULL);
}

/* Reads FILE_MANAGER="..." from ~/.config/infynitae/config. Returns TRUE if infynitae-files
 * should answer org.freedesktop.FileManager1 (unset, empty, "auto", or "infynitae-files"). */
static gboolean config_wants_infynitae_files(void) {
    char *cfg_path = g_build_filename(g_get_home_dir(), ".config", "infynitae", "config", NULL);
    gchar *contents = NULL;
    gboolean ok = TRUE;
    if (!g_file_get_contents(cfg_path, &contents, NULL, NULL)) {
        g_free(cfg_path);
        return TRUE;
    }
    g_free(cfg_path);

    char *val = NULL;
    gchar **lines = g_strsplit(contents, "\n", -1);
    for (int i = 0; lines && lines[i]; i++) {
        char *p = lines[i];
        while (*p == ' ' || *p == '\t') p++;
        if (strncmp(p, "FILE_MANAGER=", 13) != 0) continue;
        p += 13;
        char *end = p + strlen(p);
        while (end > p && (end[-1] == ' ' || end[-1] == '\t' || end[-1] == '\r')) end--;
        if (end - p >= 2 && ((p[0] == '"' && end[-1] == '"') || (p[0] == '\'' && end[-1] == '\''))) {
            p++;
            end--;
        }
        g_free(val);
        val = g_strndup(p, (gsize)(end - p));
    }
    g_strfreev(lines);
    g_free(contents);

    if (val && *val != '\0' && strcmp(val, "auto") != 0 && strcmp(val, "infynitae-files") != 0) {
        ok = FALSE;
    }
    g_free(val);
    return ok;
}

static gboolean should_own_file_manager(void) {
    char *bin = files_bin_path();
    gboolean has_bin = g_file_test(bin, G_FILE_TEST_IS_EXECUTABLE);
    g_free(bin);
    return has_bin && config_wants_infynitae_files();
}

/* Converts a file:// URI or an absolute local path to a newly allocated path; returns NULL for
 * non-local schemes (http://, smb://, etc.) or invalid URIs. */
static char *uri_to_local_path(const char *uri) {
    if (!uri || !*uri) return NULL;
    if (uri[0] == '/') return g_strdup(uri);
    if (g_str_has_prefix(uri, "file://")) {
        return g_filename_from_uri(uri, NULL, NULL);
    }
    return NULL;
}

static gboolean spawn_files(const char *bin, const char *flag, const char *path, GError **err) {
    const char *argv[4];
    int n = 0;
    argv[n++] = bin;
    if (flag) argv[n++] = flag;
    argv[n++] = path;
    argv[n] = NULL;
    return g_spawn_async(NULL, (gchar **)argv, NULL, G_SPAWN_DEFAULT, NULL, NULL, NULL, err);
}

static void fm_method_call(GDBusConnection *connection, const gchar *sender,
                           const gchar *object_path, const gchar *interface_name,
                           const gchar *method_name, GVariant *parameters,
                           GDBusMethodInvocation *invocation, gpointer user_data) {
    (void)connection; (void)sender; (void)object_path; (void)interface_name; (void)user_data;

    gboolean is_folders = (strcmp(method_name, "ShowFolders") == 0);
    gboolean is_items = (strcmp(method_name, "ShowItems") == 0 ||
                         strcmp(method_name, "ShowItemProperties") == 0);
    if (!is_folders && !is_items) {
        g_dbus_method_invocation_return_error(invocation, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_METHOD,
                                              "Unknown method %s", method_name);
        return;
    }

    const gchar **uris = NULL;
    const gchar *startup_id = NULL;
    g_variant_get(parameters, "(^a&s&s)", &uris, &startup_id);
    (void)startup_id;

    char *bin = files_bin_path();
    if (!g_file_test(bin, G_FILE_TEST_IS_EXECUTABLE)) {
        g_free(bin);
        g_free(uris);
        g_dbus_method_invocation_return_error(invocation, G_DBUS_ERROR, G_DBUS_ERROR_FAILED,
                                              "infynitae-files is not installed");
        return;
    }

    ensure_wayland_display();
    int opened = 0;
    GError *first_err = NULL;
    for (int i = 0; uris && uris[i] && opened < FM_MAX_URIS; i++) {
        char *path = uri_to_local_path(uris[i]);
        if (!path) continue;
        const char *flag = is_items ? "--select" : (opened > 0 ? "--tab" : NULL);
        GError *err = NULL;
        if (spawn_files(bin, flag, path, &err)) {
            opened++;
        } else if (!first_err) {
            first_err = err;
        } else {
            g_clear_error(&err);
        }
        g_free(path);
    }

    g_free(bin);
    g_free(uris);

    if (opened > 0) {
        g_clear_error(&first_err);
        g_dbus_method_invocation_return_value(invocation, NULL);
    } else if (first_err) {
        g_dbus_method_invocation_return_error(invocation, G_DBUS_ERROR, G_DBUS_ERROR_FAILED,
                                              "Could not start infynitae-files: %s",
                                              first_err->message);
        g_clear_error(&first_err);
    } else {
        g_dbus_method_invocation_return_error(invocation, G_DBUS_ERROR, G_DBUS_ERROR_INVALID_ARGS,
                                              "No valid local file:// URIs provided");
    }
}

static const GDBusInterfaceVTable fm_vtable = { fm_method_call, NULL, NULL, { 0 } };

static void fm_on_bus_acquired(GDBusConnection *connection, const gchar *name, gpointer user_data) {
    (void)name; (void)user_data;
    if (!fm_node_info)
        fm_node_info = g_dbus_node_info_new_for_xml(fm_xml, NULL);
    if (fm_reg_id && fm_conn) {
        g_dbus_connection_unregister_object(fm_conn, fm_reg_id);
        fm_reg_id = 0;
    }
    g_clear_object(&fm_conn);
    fm_conn = g_object_ref(connection);

    GError *err = NULL;
    fm_reg_id = g_dbus_connection_register_object(connection, FM_OBJ_PATH,
                                                  fm_node_info->interfaces[0],
                                                  &fm_vtable, NULL, NULL, &err);
    if (!fm_reg_id) {
        g_printerr("[infynitae-portal] FileManager1 not registered: %s\n",
                   err ? err->message : "?");
        g_clear_error(&err);
    }
}

static void fm_release(void) {
    if (fm_reg_id && fm_conn) {
        g_dbus_connection_unregister_object(fm_conn, fm_reg_id);
        fm_reg_id = 0;
    }
    g_clear_object(&fm_conn);
    if (fm_owner_id) {
        g_bus_unown_name(fm_owner_id);
        fm_owner_id = 0;
    }
}

static void fm_claim(void) {
    if (fm_owner_id) return;
    fm_owner_id = g_bus_own_name(G_BUS_TYPE_SESSION, FM_BUS_NAME, G_BUS_NAME_OWNER_FLAGS_NONE,
                                 fm_on_bus_acquired, NULL, NULL, NULL, NULL);
}

void portal_file_manager_init(void) {
    if (should_own_file_manager()) fm_claim();
}

void portal_file_manager_config_changed(void) {
    if (should_own_file_manager()) {
        fm_claim();
    } else {
        fm_release();
    }
}

void portal_file_manager_shutdown(void) {
    fm_release();
    g_clear_pointer(&fm_node_info, g_dbus_node_info_unref);
}
