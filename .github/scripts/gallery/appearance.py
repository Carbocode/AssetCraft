"""Supply the dark appearance preference on the isolated capture session bus."""

from gi.repository import Gio, GLib


DESTINATION = "org.freedesktop.portal.Desktop"
OBJECT = "/org/freedesktop/portal/desktop"
INTERFACE = "org.freedesktop.portal.Settings"
INTROSPECTION = """
<node>
  <interface name="org.freedesktop.portal.Settings">
    <method name="ReadOne">
      <arg type="s" direction="in" />
      <arg type="s" direction="in" />
      <arg type="v" direction="out" />
    </method>
  </interface>
</node>
"""


def read_setting(_connection, _sender, _path, _interface, _method, parameters, invocation):
    if parameters.unpack() == ("org.freedesktop.appearance", "color-scheme"):
        invocation.return_value(GLib.Variant("(v)", (GLib.Variant("u", 1),)))
    else:
        invocation.return_dbus_error(f"{INTERFACE}.NotFound", "Setting has no override")


def main():
    connection = Gio.bus_get_sync(Gio.BusType.SESSION)
    info = Gio.DBusNodeInfo.new_for_xml(INTROSPECTION)
    connection.register_object(OBJECT, info.interfaces[0], read_setting)
    Gio.bus_own_name_on_connection(connection, DESTINATION, Gio.BusNameOwnerFlags.NONE)
    GLib.MainLoop().run()


if __name__ == "__main__":
    main()
