"""Private desktop GUI driver. Only the launcher supplies the target PID and desktop."""

import csv
import ctypes
from ctypes import wintypes
import io
import re
import struct
import subprocess
import time

from PIL import Image, ImageChops, ImageOps
import pywintypes
import win32api
import win32con as wc
import win32gui as gui
import win32process
import win32service


def desktop_name(desktop):
    return win32service.GetUserObjectInformation(desktop, wc.UOI_NAME)


def assert_private(name):
    current = win32service.OpenInputDesktop(0, False, wc.DESKTOP_READOBJECTS)
    try:
        if not re.fullmatch(r"UtterlaneIcedQA-[0-9a-f]{32}", name) or desktop_name(current) == name:
            raise RuntimeError("Refusing to drive the input desktop or an unnamed test target")
    finally:
        current.CloseDesktop()


def until(description, check, timeout=12):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        result = check()
        if result:
            return result
        time.sleep(0.15)
    raise TimeoutError(description)


class Driver:
    check_desktop = staticmethod(assert_private)

    def __init__(self, name, pid, artifacts, ocr):
        self.desktop = win32service.GetThreadDesktop(win32api.GetCurrentThreadId())
        if desktop_name(self.desktop) != name:
            raise RuntimeError("Test driver is outside its assigned desktop")
        self.name = name
        self.check_desktop(name)
        self.pid = pid
        self.artifacts = artifacts
        self.ocr = ocr
        self.observation = None

    def window(self, title):
        def find():
            try:
                # EnumDesktopWindows on an empty, newly created desktop may return FALSE without setting last error.
                win32api.SetLastError(0)
                windows = self.desktop.EnumDesktopWindows()
            except pywintypes.error as error:
                if error.winerror not in (0, 5):
                    raise
                return None
            for hwnd in windows:
                if win32process.GetWindowThreadProcessId(hwnd)[1] == self.pid and gui.IsWindowVisible(hwnd) and gui.GetWindowText(hwnd) == title:
                    self.verify(hwnd, title)
                    # A DPI-unaware window can render a 460-unit image into the corner of a 920-pixel bitmap. Match its native coordinates for both readback and targeted messages.
                    get_dpi = ctypes.windll.user32.GetWindowDpiAwarenessContext
                    get_dpi.argtypes, get_dpi.restype = [wintypes.HWND], wintypes.HANDLE
                    set_dpi = ctypes.windll.user32.SetThreadDpiAwarenessContext
                    set_dpi.argtypes, set_dpi.restype = [wintypes.HANDLE], wintypes.HANDLE
                    if not set_dpi(get_dpi(int(hwnd))):
                        raise RuntimeError("Cannot match the window's DPI awareness")
                    print(f"WINDOW desktop={self.name} pid={self.pid} hwnd={hwnd} title={title!r}", flush=True)
                    return int(hwnd)
        return until(f"No visible owned window titled {title!r}", find)

    def verify(self, hwnd, title):
        self.check_desktop(self.name)
        tid, pid = win32process.GetWindowThreadProcessId(hwnd)
        if pid != self.pid or desktop_name(win32service.GetThreadDesktop(tid)) != self.name or gui.GetWindowText(hwnd) != title:
            raise RuntimeError(f"Window identity changed: {hwnd}, expected {title!r}")

    def capture(self, hwnd, title):
        self.verify(hwnd, title)
        # A non-input desktop is not normally composited. Ask this HWND to service a normal paint before reading its frame.
        gui.RedrawWindow(hwnd, None, 0, wc.RDW_INVALIDATE | wc.RDW_UPDATENOW)
        _, _, width, height = gui.GetClientRect(hwnd)
        if not (0 < width <= 8192 and 0 < height <= 8192):
            raise RuntimeError(f"Invalid client dimensions {width}x{height}")
        source = gui.GetDC(hwnd)
        try:
            memory = gui.CreateCompatibleDC(source)
            try:
                bitmap = gui.CreateCompatibleBitmap(source, width, height)
                try:
                    old = gui.SelectObject(memory, bitmap)
                    try:
                        # Ask ONLY this HWND to render its client into memory. No desktop DC, screen crop, or fallback to a global screenshot.
                        paint = ctypes.windll.user32.PrintWindow
                        paint.argtypes = [wintypes.HWND, wintypes.HDC, wintypes.UINT]
                        if not paint(hwnd, int(memory), 3):  # PW_CLIENTONLY | PW_RENDERFULLCONTENT
                            raise RuntimeError(f"PrintWindow could not read the client of {title!r}")
                    finally:
                        gui.SelectObject(memory, old)
                    info = struct.pack("<IiiHHIIiiII", 40, width, -height, 1, 32, 0, 0, 0, 0, 0, 0)
                    pixels = ctypes.create_string_buffer(width * height * 4)
                    read = ctypes.windll.gdi32.GetDIBits
                    read.argtypes = [wintypes.HDC, wintypes.HBITMAP, wintypes.UINT, wintypes.UINT, ctypes.c_void_p, ctypes.c_void_p, wintypes.UINT]
                    header = ctypes.create_string_buffer(info)
                    if read(int(memory), int(bitmap), 0, height, pixels, header, 0) != height:
                        raise RuntimeError("Incomplete owned-window bitmap")
                    return Image.frombytes("RGB", (width, height), pixels.raw, "raw", "BGRX")
                finally:
                    gui.DeleteObject(bitmap)
            finally:
                gui.DeleteDC(memory)
        finally:
            gui.ReleaseDC(hwnd, source)

    def observe(self, hwnd, title, stage, theme, labels, *, stable=False, text_region=None, dimmed=False):
        path = self.artifacts / stage
        theme_bg = (241, 245, 251) if theme == "light" else (14, 23, 39)
        if dimmed:
            # The Settings confirmation dims its parent with a 38% black scrim.
            theme_bg = tuple(round(channel * 0.62) for channel in theme_bg)
        last = None
        missing = list(labels)

        def inspect():
            nonlocal last, missing
            image = self.capture(hwnd, title)
            # Preserve the original, even when the compositor returns a successful but blank capture.
            raw = image.tobytes()
            if raw == last:
                return None
            last = raw
            image.save(path.with_suffix(".png"))
            # The approved background must occupy real area. An OCR read of the word "Dark" alone does not establish a dark workspace.
            counts = image.resize((160, 120), Image.Resampling.NEAREST).getcolors(160 * 120)
            background = sum(count for count, rgb in counts if max(abs(a - b) for a, b in zip(theme_bg, rgb)) <= 3)
            if background < 192:
                missing = [f"{theme} client background ({background}/19200 sample pixels)"]
                return None
            source = image if text_region is None else image.crop(text_region)
            original_gray = ImageOps.grayscale(source)
            gray = original_gray
            if theme == "dark":
                gray = ImageOps.invert(gray)
            stream = io.BytesIO()
            gray.resize((image.width * 2, image.height * 2), Image.Resampling.BICUBIC).save(stream, format="PNG")
            matches = {}
            missing = list(labels)
            # Sparse-layout OCR can omit entire solid buttons; block-layout OCR on exactly the same pixels recovers the label and its rectangle.
            modes = ("11", "6", "button-ink", "unscaled")
            if theme == "light":
                # Outlined light-theme commands keep dark lettering on a white panel. The plain
                # grayscale keeps that large bright card, and sparse layout analysis can drop the
                # button row entirely; masking to the dark ink alone leaves the lettering readable.
                modes += ("dark-ink",)
            if theme == "dark":
                # Preserve both polarities of mixed-contrast dark windows: a primary button has dark ink, while outlined commands have light ink.
                modes += ("native-polarity", "light-ink")
            for mode in (("label-region",) if text_region is not None else modes):
                segmentation = {"button-ink": "11", "native-polarity": "3", "light-ink": "11", "unscaled": "12", "dark-ink": "11"}.get(mode, mode)
                scale = 2
                if mode == "label-region":
                    scale, segmentation = 1, "7"
                    ink = original_gray
                    if ink.resize((1, 1), Image.Resampling.BOX).getpixel((0, 0)) < 128:
                        ink = ImageOps.invert(ink)
                    stream = io.BytesIO()
                    ImageOps.expand(ink, border=12, fill=255).save(stream, format="PNG")
                elif mode == "button-ink":
                    # A colored button's text can disappear into the panel in grayscale. Keep the actual theme's button ink and OCR the same pixels at the same scale.
                    ink = (255, 255, 255) if theme == "light" else (8, 41, 87)
                    red, green, blue = [band.point(lambda n, target=color: 255 if abs(n - target) <= 8 else 0)
                                        for band, color in zip(image.split(), ink)]
                    mask = ImageOps.invert(ImageChops.darker(red, ImageChops.darker(green, blue)))
                    stream = io.BytesIO()
                    mask.resize((image.width * 2, image.height * 2), Image.Resampling.BICUBIC).save(stream, format="PNG")
                elif mode in ("native-polarity", "light-ink"):
                    gray = original_gray if mode == "native-polarity" else original_gray.point(lambda n: 0 if n >= 212 else 255)
                    stream = io.BytesIO()
                    gray.resize((image.width * 2, image.height * 2), Image.Resampling.BICUBIC).save(stream, format="PNG")
                elif mode == "dark-ink":
                    # Command outlines measure near luminance 128 and the panel near 255; label ink
                    # measures near 36. Keep only that ink so an outline cannot merge into a label.
                    gray = original_gray.point(lambda n: 0 if n <= 110 else 255)
                    stream = io.BytesIO()
                    gray.resize((image.width * 2, image.height * 2), Image.Resampling.BICUBIC).save(stream, format="PNG")
                elif mode == "unscaled":
                    # Scaling can hide the lettering inside outlined buttons on an already high-DPI client.
                    scale = 1
                    stream = io.BytesIO()
                    native = ImageOps.invert(original_gray) if theme == "dark" else image
                    native.save(stream, format="PNG")
                run = subprocess.run([self.ocr, "stdin", "stdout", "-l", "eng", "--psm", segmentation, "tsv"],
                                     input=stream.getvalue(), capture_output=True, timeout=10, check=True,
                                     creationflags=subprocess.CREATE_NO_WINDOW)
                tsv = run.stdout.decode("utf-8")
                path.with_suffix(f".psm{mode}.tsv").write_text(tsv, encoding="utf-8", newline="")
                rows = [r for r in csv.DictReader(io.StringIO(tsv), delimiter="\t", quoting=csv.QUOTE_NONE) if r["level"] == "5" and r["text"].strip()]
                for label in missing:
                    hits = locate(rows, label, source.width + (24 if text_region else 0), scale)
                    if text_region is not None:
                        left, top, _, _ = text_region
                        hits = [(x + left - 12, y + top - 12) for x, y in hits]
                    matches[label] = hits
                missing = [label for label in missing if not matches[label]]
                if not missing:
                    break
            if missing:
                return None
            if stable and self.capture(hwnd, title).tobytes() != raw:
                # Startup can reflow Home while OCR is running. Observe the settled frame rather than targeting a previous layout.
                missing = ["stable startup layout"]
                return None
            self.observation = (hwnd, title, image)
            print(f"PIXELS {path.with_suffix('.png')} {image.size} background={background}/19200 OCR={labels}", flush=True)
            return matches

        try:
            return until(f"Missing evidence in {stage}", inspect)
        except TimeoutError as exc:
            raise RuntimeError(f"{stage}: no pixel witness for {missing}; inspect {path}.png and any .tsv") from exc

    def click(self, hwnd, title, hits):
        if len(hits) != 1:
            raise RuntimeError(f"Refusing ambiguous or absent click target: {hits}")
        x, y = hits[0]
        if self.observation is None or self.observation[:2] != (hwnd, title):
            raise RuntimeError("Click has no matching observation")
        before = self.observation[2]
        self.observation = None
        now = self.capture(hwnd, title)
        width, height = now.size
        if now.size != before.size or not (0 < x < width and 0 < y < height):
            raise RuntimeError("Click is outside the target client")
        # A service event can insert a notice and move the row while OCR is running. Never click a stale position (especially next to Copy/Discard).
        box = max(0, x - 48), max(0, y - 12), min(width, x + 48), min(height, y + 12)
        if before.crop(box).tobytes() != now.crop(box).tobytes():
            raise RuntimeError("The visible control changed before the click")
        pos = win32api.MAKELONG(x, y)
        print(f"CLICK pid={self.pid} hwnd={hwnd} client=({x},{y})", flush=True)
        for message, key in [(wc.WM_MOUSEMOVE, 0), (wc.WM_LBUTTONDOWN, wc.MK_LBUTTON), (wc.WM_LBUTTONUP, 0)]:
            # Let winit consume motion, press and release individually; the Iced event batch uses its last known cursor for hit-testing all three.
            self.verify(hwnd, title)
            gui.SendMessageTimeout(hwnd, message, key, pos, wc.SMTO_ABORTIFHUNG, 3000)
            gui.RedrawWindow(hwnd, None, 0, wc.RDW_INVALIDATE | wc.RDW_UPDATENOW)

    def post(self, hwnd, title, message, key=0, pos=0):
        self.verify(hwnd, title)
        gui.PostMessage(hwnd, message, key, pos)

    def key(self, hwnd, title, key):
        self.verify(hwnd, title)
        scan = win32api.MapVirtualKey(key, 0) << 16
        # A navigation key may change the title before its release is queued.
        gui.PostMessage(hwnd, wc.WM_KEYDOWN, key, scan | 1)
        if gui.IsWindow(hwnd) and win32process.GetWindowThreadProcessId(hwnd)[1] == self.pid:
            gui.PostMessage(hwnd, wc.WM_KEYUP, key, scan | 0xC0000001)

    def escape(self, hwnd, title):
        self.key(hwnd, title, wc.VK_ESCAPE)

    def dismiss_on_escape(self, hwnd, title):
        # Iced dismisses Settings on KeyPressed. Its HWND may be destroyed before key-up; no physical key was pressed and no release should be delivered to a different window.
        scan = win32api.MapVirtualKey(wc.VK_ESCAPE, 0) << 16
        self.post(hwnd, title, wc.WM_KEYDOWN, wc.VK_ESCAPE, scan | 1)
        until("Escape did not close Settings", lambda: not gui.IsWindow(hwnd))

    def keyboard_activate(self, hwnd, title, hits, theme, stage, *, default_focus=False, wait_for_focus=False,
                          half_width=12, min_ring_distance=9, glyph_ink=None):
        """Press Enter only when both horizontal edges of a visible focus ring bracket the OCR-verified control text."""
        if len(hits) != 1 or self.observation is None or self.observation[:2] != (hwnd, title):
            raise RuntimeError("Keyboard target lacks a unique current observation")
        x, y = hits[0]
        before = self.observation[2]
        dpi = ctypes.windll.user32.GetDpiForWindow(hwnd) / 96
        primary = (21, 94, 204) if theme == "light" else (164, 199, 255)
        target = (x - round(half_width * dpi), y - round(26 * dpi), x + round(half_width * dpi), y + round(26 * dpi))
        original = before.crop(target)
        def ring(image):
            patch = image.crop(target)
            above, below = set(), set()
            for row in range(patch.height):
                distance = row - (y - target[1])
                if not min_ring_distance * dpi < abs(distance) < 25 * dpi:
                    continue
                ink = patch.getpixel((0, row))
                if default_focus:
                    # The newly opened confirmation already owns focus. Its contrasting inner stroke must be visibly surrounded by primary fill on both sides of the label.
                    contrast = (255, 255, 255) if theme == "light" else (8, 41, 87)
                    inset = max(2, round(2 * dpi))
                    if ink == contrast and 0 <= row - inset and row + inset < patch.height and all(
                        patch.getpixel((col, row)) == contrast and patch.getpixel((col, row - inset)) == primary
                        and patch.getpixel((col, row + inset)) == primary for col in range(patch.width)
                    ):
                        (above if distance < 0 else below).add(ink)
                    continue
                if ink not in (primary, (255, 255, 255), (21, 38, 63), (8, 41, 87), (233, 239, 252)):
                    continue
                if all(patch.getpixel((col, row)) == ink and original.getpixel((col, row)) != ink for col in range(patch.width)):
                    (above if distance < 0 else below).add(ink)
            return bool(above & below)
        deadline = time.monotonic() + 20
        for count in ([0] if default_focus or wait_for_focus else range(1, 31)):
            if time.monotonic() >= deadline:
                break
            if wait_for_focus:
                try:
                    def focused_frame():
                        image = self.capture(hwnd, title)
                        return image if ring(image) else None
                    after = until(f"Waiting for the UI to focus {stage}", focused_frame, timeout=5)
                except TimeoutError:
                    break
            elif default_focus:
                after = self.capture(hwnd, title)
            else:
                self.key(hwnd, title, wc.VK_TAB)
                # A Tab is safe to repeat, an activation is not. Wait for a frame change, avoiding key repeats while a render is pending.
                try:
                    def changed():
                        image = self.capture(hwnd, title)
                        return image if image.tobytes() != before.tobytes() else None
                    after = until("No changed Tab frame", changed, timeout=1.2)
                except TimeoutError:
                    continue
            if ring(after):
                # A previous Tab can still be painting. Verify that the identified focus and label persist before activating anything near a destructive action.
                time.sleep(0.15)
                confirmed = self.capture(hwnd, title)
                if confirmed.size != self.observation[2].size or not ring(confirmed):
                    raise RuntimeError("Keyboard focus changed before activation; Enter not sent")
                label_half_width = min(24, round(half_width * dpi))
                box = (x - label_half_width, y - 8, x + label_half_width, y + 8)
                previous = self.observation[2].crop(box)
                current = confirmed.crop(box)
                if glyph_ink is None:
                    same_target = current.tobytes() == previous.tobytes()
                else:
                    # The Quit icon retains its ink when keyboard focus tints the whole button background.
                    shape = lambda image: [pixel == glyph_ink for pixel in image.getdata()]
                    reference = shape(previous)
                    same_target = any(reference) and shape(current) == reference
                if not same_target:
                    confirmed.save(self.artifacts / f"{stage}-changed.png")
                    raise RuntimeError("Keyboard target label changed after observation")
                confirmed.save(self.artifacts / f"{stage}-focused.png")
                print(f"FOCUS pid={self.pid} hwnd={hwnd} tabs={count} target=({x},{y})", flush=True)
                self.key(hwnd, title, wc.VK_RETURN)
                return confirmed
            before = after
        before.save(self.artifacts / f"{stage}-last-tab.png")
        raise RuntimeError(f"No keyboard focus ring on {stage}; Enter not sent")

def locate(rows, phrase, width, scale=2):
    """Use adjacent OCR words on one visual line. Click the middle word, never whitespace between separate controls."""
    words = [word.lower().strip(".…,:;|•·()") for word in phrase.split()]
    normalized = [r["text"].lower().strip(".…,:;|•·()") for r in rows]
    hits = []
    for index in range(len(rows) - len(words) + 1):
        if normalized[index:index + len(words)] != words:
            continue
        group = rows[index:index + len(words)]
        if any(tuple(r[k] for k in ("block_num", "par_num", "line_num")) != tuple(group[0][k] for k in ("block_num", "par_num", "line_num")) for r in group):
            continue
        word = group[len(group) // 2]
        x = (2 * int(word["left"]) + int(word["width"])) // (2 * scale)
        y = (2 * int(word["top"]) + int(word["height"])) // (2 * scale)
        # Exclude Home's distinct "Recording settings" button in the content area.
        if phrase != "Settings" or x < width * 0.20:
            hits.append((x, y))
    return hits
