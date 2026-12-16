"""Drive the real desktop window through Linux accessibility and capture it."""

import os
from pathlib import Path
import subprocess
import sys
import time

import pyatspi
from gi.repository import GLib
from PIL import Image


SAMPLES = {
    "raster": "Orbit.png",
    "raw": "Sony landscape.ARW",
    "vector": "Orbit.svg",
    "document": "Orbital field notes.pdf",
    "layered": "Orbit.psd",
    "cad": "Orbit.dxf",
    "gif": "Orbit.gif",
    "video": "Orbit.mov",
    "audio": "Orbital signal.wav",
    "lottie": "Orbit.json",
    "font": "Open Sans Bold.ttf",
    "texture": "Orbit.ktx",
    "hdr": "Orbit.hdr",
    "material": "Orbit.mtlx",
    "palette": "Orbit.gpl",
    "model": "Orbit.obj",
}


def run(*args):
    subprocess.run(args, check=True, timeout=30)


def nodes(root):
    if root is not None:
        yield root
        for child in root:
            yield from nodes(child)


def wait_for(description, lookup, app):
    end = time.monotonic() + 35
    while time.monotonic() < end:
        if app.poll() is not None:
            raise RuntimeError(f"Desktop exited while waiting for {description}")
        try:
            if result := lookup():
                return result
        except GLib.Error:
            # AT-SPI can retire a node between frames while switching views.
            pass
        time.sleep(0.15)
    raise RuntimeError(f"Timed out waiting for {description}")


class Capture:
    def __init__(self, process, output):
        self.process = process
        self.output = output
        self.desktop = pyatspi.Registry.getDesktop(0)
        self.window = wait_for("the X11 window", self.window_id, process)
        self.application = wait_for(
            "AssetCraft in AT-SPI",
            lambda: next((app for app in self.desktop if app.name == "assetcraft-desktop"), None),
            process,
        )

    def window_id(self):
        found = subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--pid", str(self.process.pid)],
            capture_output=True, text=True, timeout=5,
        )
        return found.stdout.splitlines()[0] if found.returncode == 0 else None

    def find(self, name, role):
        roles = role if isinstance(role, (tuple, list, set)) else (role,)
        return next((node for node in nodes(self.application)
                     if node.name == name and node.getRole() in roles), None)

    def find_inspector_toggle(self):
        return (
            self.find("Inspector", (pyatspi.ROLE_TOGGLE_BUTTON, pyatspi.ROLE_PUSH_BUTTON))
            or self.find("Hide inspector", (pyatspi.ROLE_PUSH_BUTTON, pyatspi.ROLE_TOGGLE_BUTTON))
        )

    def click_node(self, node, name, count=1):
        x, y, width, height = node.queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
        if width <= 0 or height <= 0:
            raise RuntimeError(f"Control {name} has no visible bounds")
        run("xdotool", "mousemove", str(x + width // 2), str(y + height // 2),
            "click", "--repeat", str(count), "1", "mousemove", "1390", "920")

    def click(self, name, role, count=1):
        node = wait_for(name, lambda: self.find(name, role), self.process)
        self.click_node(node, name, count=count)

    def dismiss_ocr_prompt(self):
        if any(node.name.startswith("Welcome to AssetCraft") for node in nodes(self.application)):
            if self.find("Skip", pyatspi.ROLE_PUSH_BUTTON) is not None:
                self.click("Skip", pyatspi.ROLE_PUSH_BUTTON)
                wait_for(
                    "Onboarding prompt dismissal",
                    lambda: not any(
                        node.name.startswith("Welcome to AssetCraft")
                        for node in nodes(self.application)
                    ),
                    self.process,
                )
                return True
        if any(node.name == "Download local OCR models" for node in nodes(self.application)):
            if self.find("Cancel", pyatspi.ROLE_PUSH_BUTTON) is not None:
                self.click("Cancel", pyatspi.ROLE_PUSH_BUTTON)
                wait_for(
                    "OCR prompt dismissal",
                    lambda: not any(
                        node.name == "Download local OCR models"
                        for node in nodes(self.application)
                    ),
                    self.process,
                )
                return True
        return False

    def ready(self):
        labels = [node.name for node in nodes(self.application)
                  if node.getRole() in {pyatspi.ROLE_LABEL, pyatspi.ROLE_STATUS_BAR, pyatspi.ROLE_ALERT}]
        for label in labels:
            if label.startswith(("Preview unavailable", "Could not open preview",
                                 "Could not open 3D preview", "Original unavailable",
                                 "Playback unavailable", "Font preview unavailable",
                                 "Waveform unavailable", "Could not draw")):
                raise RuntimeError(label)
        return not any(label.startswith("Loading ") for label in labels)

    def screenshot(self, name):
        wait_for(f"{name} viewer render", self.ready, self.process)
        # Some viewers publish pixels in the frame immediately after their status changes.
        time.sleep(0.65)
        tree = "\n".join(f"{node.getRoleName()}\t{node.name}" for node in nodes(self.application))
        (self.output / "accessibility" / f"{name}.txt").write_text(tree, encoding="utf-8")
        path = self.output / f"{name}.png"

        def capture_dark_window():
            run("import", "-window", self.window, str(path))
            with Image.open(path) as image:
                # The left edge is the sidebar background in all these scenes.
                return max(image.convert("RGB").getpixel((4, image.height // 2))) < 96

        wait_for(f"{name} in dark mode", capture_dark_window, self.process)


def with_app(executable, path, output, render):
    with (output / "desktop.log").open("a", encoding="utf-8") as log:
        process = subprocess.Popen([executable, path], stdout=log, stderr=log)
        try:
            render(Capture(process, output))
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def library(capture):
    def library_item():
        if capture.dismiss_ocr_prompt():
            return None
        return capture.find("Orbit.png", pyatspi.ROLE_LIST_ITEM)

    wait_for("library grid", library_item, capture.process)
    grid = capture.find("Grid", pyatspi.ROLE_RADIO_BUTTON)
    if grid is not None:
        capture.click("Grid", pyatspi.ROLE_RADIO_BUTTON)
    elif capture.find("View: Justified", pyatspi.ROLE_PUSH_BUTTON) is not None:
        capture.click("View: Justified", pyatspi.ROLE_PUSH_BUTTON)
        capture.click(
            "Grid",
            (pyatspi.ROLE_MENU_ITEM, pyatspi.ROLE_CHECK_MENU_ITEM, pyatspi.ROLE_RADIO_MENU_ITEM, pyatspi.ROLE_PUSH_BUTTON),
        )
    inspector = wait_for("Inspector toggle", capture.find_inspector_toggle, capture.process)
    capture.click_node(inspector, "Inspector toggle")
    capture.screenshot("library")


def viewers(capture):
    def hide_inspector_button():
        if capture.dismiss_ocr_prompt():
            return None
        return capture.find_inspector_toggle()

    inspector = wait_for("Inspector toggle", hide_inspector_button, capture.process)
    capture.click_node(inspector, "Inspector toggle")
    for key, name in SAMPLES.items():
        capture.click(name, pyatspi.ROLE_LIST_ITEM, count=2)
        wait_for("the asset viewer", lambda: capture.find("Asset viewer", pyatspi.ROLE_PANEL), capture.process)
        capture.screenshot(key)
        if key == "font":
            capture.click("Glyphs", pyatspi.ROLE_RADIO_BUTTON)
            capture.screenshot("glyphs")
        elif key == "model":
            if capture.find("Wireframe", pyatspi.ROLE_CHECK_BOX) is not None:
                capture.click("Wireframe", pyatspi.ROLE_CHECK_BOX)
            else:
                capture.click("Shading", pyatspi.ROLE_PUSH_BUTTON)
                capture.click(
                    "Wireframe",
                    (pyatspi.ROLE_MENU_ITEM, pyatspi.ROLE_CHECK_MENU_ITEM, pyatspi.ROLE_RADIO_MENU_ITEM, pyatspi.ROLE_PUSH_BUTTON),
                )
            capture.screenshot("wireframe")
        capture.click("Files", pyatspi.ROLE_PUSH_BUTTON)
        wait_for("the file browser", lambda: capture.find("Files and folders", pyatspi.ROLE_LIST_BOX), capture.process)


def main(executable, demo, catalog, output):
    if not os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY"):
        raise RuntimeError("Run gallery capture inside its isolated X11 display")
    (output / "accessibility").mkdir(parents=True, exist_ok=True)
    with_app(executable, catalog, output, library)
    with_app(executable, demo, output, viewers)


if __name__ == "__main__":
    main(*(Path(value).resolve() for value in sys.argv[1:]))
