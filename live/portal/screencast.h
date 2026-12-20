/* Screen sharing for Infynitae's portal (screencast.c): a screen or a window into a PipeWire stream. */
#pragma once
#include <gio/gio.h>

/* ScreenCast source types and cursor modes (the portal's numbers) */
#define CAST_MONITOR 1
#define CAST_WINDOW 2
#define CURSOR_HIDDEN 1
#define CURSOR_EMBEDDED 2

typedef struct Cast Cast;
struct wl_display;

/* `streams` is the a(ua{sv}) a Start answers with, or NULL: nothing was picked or it failed */
typedef void (*CastStarted)(GVariant *streams, gpointer data);
/* the compositor stopped the share (the window closed, the screen went) */
typedef void (*CastEnded)(gpointer data);

/* Discovers WAYLAND_DISPLAY from systemd's user manager when started before import-environment. */
void learn_wayland_display(void);
/* Refreshes WAYLAND_DISPLAY from systemd's user manager (e.g. after a compositor restart). */
void refresh_wayland_display(void);
/* Ensures WAYLAND_DISPLAY points to a live socket before spawning Wayland child helpers. */
void ensure_wayland_display(void);
/* Connects to the compositor, refreshing WAYLAND_DISPLAY from systemd if the first attempt fails. */
struct wl_display *portal_wl_connect(void);
/* Attaches a GLib GSource for `display` using prepare_read/flush/read_events/dispatch_pending.
 * Calls `on_disconnect` and removes itself if the compositor disconnects or errors. */
guint portal_wl_source_add(struct wl_display *display, void (*on_disconnect)(void));
/* A cast, or NULL when the compositor offers no capture or PipeWire is not there. */
Cast *cast_new(void);
/* The sources an app asked for (SelectSources' options: types, cursor_mode, multiple). */
void cast_select(Cast *cast, GVariant *options);
/* The output connector name of a monitor stream in `cast`, or NULL if not a monitor stream. */
const char *cast_stream_connector(const Cast *cast, guint32 node);
/* Asks which source (live/screenshare-chooser), then starts its stream. */
void cast_start(Cast *cast, CastStarted started, CastEnded ended, gpointer data);
/* Cancels a pending chooser or active streams without freeing the cast configuration. */
void cast_cancel(Cast *cast);
void cast_free(Cast *cast);
