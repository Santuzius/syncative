# Fake logind for the test instance (SYNCATIVE_TEST_LOGIND=1 in scripts/test-instance.sh), on the instance's private bus: announces sleep once the file given as the argument appears and waking once it is gone, and prints when the delay locks were released, i.e. when a real computer would go to sleep.
import os
import sys
import time
import dbus, dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

IFACE = "org.freedesktop.login1.Manager"
FLAG = sys.argv[1]
DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus()
name = dbus.service.BusName("org.freedesktop.login1", bus)

def log(text):
    print(f"fake logind: {text}", file=sys.stderr, flush=True)

class Manager(dbus.service.Object):
    asleep = False
    announced = 0.0
    locks = 0
    @dbus.service.method(IFACE, in_signature="ssss", out_signature="h")
    def Inhibit(self, what, who, why, mode):
        ours, theirs = os.pipe()
        Manager.locks += 1
        log(f"{who} holds a {mode} lock on {what}")
        GLib.io_add_watch(ours, GLib.IO_HUP, self.released)
        lock = dbus.types.UnixFd(theirs)
        os.close(theirs)
        return lock
    def released(self, ours, _):
        os.close(ours)
        Manager.locks -= 1
        if Manager.asleep and Manager.locks == 0:
            log(f"would sleep after {(time.monotonic() - Manager.announced) * 1000:.0f} ms")
        return False
    @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="ss", out_signature="v")
    def Get(self, interface, name):
        return Manager.asleep
    @dbus.service.signal(IFACE, signature="b")
    def PrepareForSleep(self, start): pass

manager = Manager(bus, "/org/freedesktop/login1")
def poll():
    asleep = os.path.exists(FLAG)
    if asleep != Manager.asleep:
        Manager.asleep, Manager.announced = asleep, time.monotonic()
        log(f"PrepareForSleep({asleep})")
        manager.PrepareForSleep(asleep)
    return True
GLib.timeout_add(100, poll)
GLib.MainLoop().run()
