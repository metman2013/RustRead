"""Uses the app in a running Android emulator the way a person would.

Expects the app to be installed and a RustRead server for the user "Sam" on
port 7878 of this computer, which the emulator knows as 10.0.2.2.
"""

import json
import re
import subprocess
import sys
import time
import urllib.request
import xml.etree.ElementTree as ET

PACKAGE = "io.github.metman2013.rustread"
FEED = "https://github.com/rust-lang/rust/releases.atom"


def adb(*args):
    result = subprocess.run(["adb", *args], capture_output=True, text=True, timeout=60)
    return result.stdout


def screen():
    adb("shell", "uiautomator", "dump", "/sdcard/ui.xml")
    try:
        return list(ET.fromstring(adb("shell", "cat", "/sdcard/ui.xml")).iter("node"))
    except ET.ParseError:
        return []


def label(node):
    return node.get("text") or node.get("content-desc") or ""


def find(description, matches, timeout=90):
    """Waits for something on screen and returns the middle of it."""
    deadline = time.time() + timeout
    nodes = []
    while time.time() < deadline:
        nodes = screen()
        for node in nodes:
            if label(node) in ("Wait", "Close app"):  # the emulator is slow
                tap(node) if label(node) == "Wait" else None
            elif matches(node):
                print("found", description, node.get("bounds"), flush=True)
                return node
        time.sleep(1)
    print("on screen:", [(label(n), n.get("bounds")) for n in nodes if label(n)])
    print("crashes:", adb("logcat", "-d", "-b", "crash"))
    ours = ("RustStdoutStderr", "Tauri", "chromium: [")
    lines = adb("logcat", "-d").splitlines()
    print("\n".join([x for x in lines if any(o in x for o in ours)][-80:]))
    sys.exit(f"never saw {description}")


def text(wanted, **options):
    return find(repr(wanted), lambda node: wanted in label(node), **options)


def tap(node):
    x1, y1, x2, y2 = map(int, re.findall(r"\d+", node.get("bounds")))
    adb("shell", "input", "tap", str((x1 + x2) // 2), str((y1 + y2) // 2))
    time.sleep(2)


def api(path, body=None):
    headers = {"X-RustRead": "1", "Content-Type": "application/json"}
    data = json.dumps(body).encode() if body else None
    request = urllib.request.Request(f"http://127.0.0.1:7979/api/{path}", data, headers)
    with urllib.request.urlopen(request, timeout=60) as response:
        return json.load(response)


adb("shell", "monkey", "-p", PACKAGE, "-c", "android.intent.category.LAUNCHER", "1")

# Its own reader, including storage and HTTPS certificates.
tap(text("Run on this device", timeout=180))
text("Welcome!")
adb("forward", "tcp:7979", "tcp:7879")
print("subscribed:", api("feeds", {"url": FEED}))
assert api("feeds")["feeds"][0]["unread"] > 0

# Back to the setup page, and on to a server without HTTPS.
tap(text("Show subscriptions"))
tap(find("the Server link", lambda node: label(node) == "Server"))
tap(find("the address field", lambda node: node.get("class") == "android.widget.EditText"))
adb("shell", "input", "text", "10.0.2.2:7878")
adb("shell", "input", "keyevent", "ENTER")
tap(text("Sam"))
text("Welcome!")

# It remembers the server.
adb("shell", "am", "force-stop", PACKAGE)
adb("shell", "monkey", "-p", PACKAGE, "-c", "android.intent.category.LAUNCHER", "1")
text("Who")
print("The Android app works")
