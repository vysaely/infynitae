"""Checks through libsecret and raw D-Bus that secret-tool alone does not show (run by tests/bus.sh, keyring unlocked)."""

import os
import sys

import gi

gi.require_version("Secret", "1")
from gi.repository import Gio, GLib, Secret  # noqa: E402

fails = 0


def check(name, got, want):
    global fails
    if got == want:
        print(f"ok   {name}")
    else:
        print(f"FAIL {name}: wanted [{want!r}], got [{got!r}]")
        fails += 1


def error_name(f):
    try:
        f()
    except GLib.Error as e:
        return Gio.DBusError.get_remote_error(e) or e.message
    return None


svc = Secret.Service.get_sync(Secret.ServiceFlags.OPEN_SESSION | Secret.ServiceFlags.LOAD_COLLECTIONS, None)
check("libsecret chose the encrypted transfer", svc.get_session_algorithms(), "dh-ietf1024-sha256-aes128-cbc-pkcs7")

# text with a newline through libsecret's encrypted session comes back exactly
text = "line one\nline two ü"
attrs = {"kind": "text"}
Secret.password_store_sync(None, attrs, Secret.COLLECTION_DEFAULT, "Text", text, None)
check("a multi-line secret round-trips", Secret.password_lookup_sync(None, attrs, None), text)
Secret.password_clear_sync(None, attrs, None)

# a session belongs to the app that opened it: another connection cannot read secrets through it
addr = os.environ["DBUS_SESSION_BUS_ADDRESS"]
flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
a = Gio.DBusConnection.new_for_address_sync(addr, flags, None, None)
b = Gio.DBusConnection.new_for_address_sync(addr, flags, None, None)


def call(conn, method, args, iface="org.freedesktop.Secret.Service", path="/org/freedesktop/secrets"):
    return conn.call_sync("org.freedesktop.secrets", path, iface, method, args, None, Gio.DBusCallFlags.NONE, 5000, None)


session = call(a, "OpenSession", GLib.Variant("(sv)", ("plain", GLib.Variant("s", "")))).unpack()[1]
blob = b"line one\nline\x00two\xff"
props = {"org.freedesktop.Secret.Item.Label": GLib.Variant("s", "Blob"),
         "org.freedesktop.Secret.Item.Attributes": GLib.Variant("a{ss}", {"kind": "blob"})}
made = call(a, "CreateItem", GLib.Variant("(a{sv}(oayays)b)", (props, (session, b"", blob, "application/octet-stream"),
                                                                True)), "org.freedesktop.Secret.Collection",
            "/org/freedesktop/secrets/collection/login").unpack()
check("CreateItem on an unlocked keyring needs no prompt", made[1], "/")
found = call(a, "SearchItems", GLib.Variant("(a{ss})", ({"kind": "blob"},))).unpack()[0]
check("the blob is found", len(found), 1)
mine = call(a, "GetSecrets", GLib.Variant("(aoo)", (found, session))).unpack()[0]
check("a binary secret round-trips byte for byte", bytes(mine[found[0]][2]), blob)
check("its content type is kept", mine[found[0]][3], "application/octet-stream")
check("another app cannot use that session",
      error_name(lambda: call(b, "GetSecrets", GLib.Variant("(aoo)", (found, session)))),
      "org.freedesktop.Secret.Error.NoSession")
a.close_sync(None)
b2 = Gio.DBusConnection.new_for_address_sync(addr, flags, None, None)
GLib.usleep(300_000)
check("a session ends with its app",
      error_name(lambda: call(b2, "GetSecrets", GLib.Variant("(aoo)", (found, session)))),
      "org.freedesktop.Secret.Error.NoSession")
check("a weak dh key is refused",
      error_name(lambda: call(b2, "OpenSession",
                              GLib.Variant("(sv)", ("dh-ietf1024-sha256-aes128-cbc-pkcs7", GLib.Variant("ay", b"\x01"))))),
      "org.freedesktop.DBus.Error.InvalidArgs")
check("an unknown algorithm is refused",
      error_name(lambda: call(b2, "OpenSession", GLib.Variant("(sv)", ("rot13", GLib.Variant("s", ""))))),
      "org.freedesktop.DBus.Error.NotSupported")
check("the login collection cannot be deleted over the bus",
      error_name(lambda: call(b2, "Delete", None, "org.freedesktop.Secret.Collection",
                              "/org/freedesktop/secrets/collection/login")),
      "org.freedesktop.DBus.Error.NotSupported")
# review 2026-11-11, 5: a session is closed only by its app
s2 = call(b2, "OpenSession", GLib.Variant("(sv)", ("plain", GLib.Variant("s", "")))).unpack()[1]
b3 = Gio.DBusConnection.new_for_address_sync(addr, flags, None, None)
call(b3, "Close", None, "org.freedesktop.Secret.Session", s2)
check("another app cannot close a session", len(call(b2, "GetSecrets", GLib.Variant("(aoo)", (found, s2))).unpack()[0]), 1)
# review 1: more attributes than the file keeps are refused, and nothing is stored
many = {f"a{i}": "v" for i in range(1025)}
big = {"org.freedesktop.Secret.Item.Label": GLib.Variant("s", "Big"),
       "org.freedesktop.Secret.Item.Attributes": GLib.Variant("a{ss}", many)}
check("an item with 1025 attributes is refused",
      error_name(lambda: call(b2, "CreateItem", GLib.Variant("(a{sv}(oayays)b)", (big, (s2, b"", b"x", "text/plain"), False)),
                              "org.freedesktop.Secret.Collection", "/org/freedesktop/secrets/collection/login")),
      "org.freedesktop.DBus.Error.InvalidArgs")
check("and was not stored", call(b2, "SearchItems", GLib.Variant("(a{ss})", ({"a1": "v"},))).unpack()[0], [])
huge = {"org.freedesktop.Secret.Item.Label": GLib.Variant("s", "Huge"),
        "org.freedesktop.Secret.Item.Attributes": GLib.Variant("a{ss}", {"kind": "huge"})}
check("a secret over 1 MiB is refused",
      error_name(lambda: call(b2, "CreateItem", GLib.Variant("(a{sv}(oayays)b)", (huge, (s2, b"", b"x" * (1024 * 1024 + 1), "text/plain"), False)),
                              "org.freedesktop.Secret.Collection", "/org/freedesktop/secrets/collection/login")),
      "org.freedesktop.DBus.Error.InvalidArgs")
# review b, 3: one app holds at most 64 sessions
b4 = Gio.DBusConnection.new_for_address_sync(addr, flags, None, None)
opened = 0
for _ in range(70):
    if error_name(lambda: call(b4, "OpenSession", GLib.Variant("(sv)", ("plain", GLib.Variant("s", ""))))) is None:
        opened += 1
check("one app opens at most 64 sessions", opened, 64)
b4.close_sync(None)
Secret.password_clear_sync(None, {"kind": "blob"}, None)
check("the blob is cleared", Secret.password_lookup_sync(None, {"kind": "blob"}, None), None)
# review 6: a prompt is run or dismissed only by the app that asked for it (leaves the keyring locked)
call(b2, "Lock", GLib.Variant("(ao)", (["/org/freedesktop/secrets/collection/login"],)))
prompt = call(b2, "Unlock", GLib.Variant("(ao)", (["/org/freedesktop/secrets/collection/login"],))).unpack()[1]
check("a locked keyring's unlock gives a prompt", prompt.startswith("/org/freedesktop/secrets/prompt/"), True)
check("another app cannot dismiss it",
      error_name(lambda: call(b3, "Dismiss", None, "org.freedesktop.Secret.Prompt", prompt)),
      "org.freedesktop.DBus.Error.AccessDenied")
check("nor run it",
      error_name(lambda: call(b3, "Prompt", GLib.Variant("(s)", ("",)), "org.freedesktop.Secret.Prompt", prompt)),
      "org.freedesktop.DBus.Error.AccessDenied")
check("its own app dismisses it", error_name(lambda: call(b2, "Dismiss", None, "org.freedesktop.Secret.Prompt", prompt)), None)
sys.exit(1 if fails else 0)
