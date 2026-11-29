"""Exercise the offline HUD as a user, using an installed Playwright Chromium."""
from os import environ
from pathlib import Path
from sys import argv

from playwright.sync_api import expect, sync_playwright


def drag(page, x, y, dx, dy):
    page.mouse.move(x, y)
    page.mouse.down()
    page.mouse.move(x + dx, y + dy, steps=6)
    page.mouse.up()


def check(page):
    hud = page.get_by_role("region", name="Floating recording controls")
    idle = hud.get_by_role("button", name="Expand floating controls")
    expect(idle).to_be_visible(timeout=2500)
    dot = idle.bounding_box()
    assert dot["width"] <= 32 and dot["height"] <= 32
    drag(page, dot["x"] + 12, dot["y"] + 12, 45, -150)
    page.mouse.move(15, 15)
    moved = idle.bounding_box()
    assert abs(moved["x"] - dot["x"] - 45) <= 2
    assert abs(moved["y"] - dot["y"] + 150) <= 2
    idle.hover()
    start = hud.get_by_role("button", name="Start recording", exact=True)
    expect(start).to_be_visible()
    start.click()
    stop = hud.get_by_role("button", name="Stop recording", exact=True)
    expect(stop).to_be_visible()
    before = hud.bounding_box()
    caption = hud.locator(".hudcaption")
    expect(caption).to_contain_text("Let us meet")
    assert hud.bounding_box()["height"] > before["height"]
    expect(caption).to_contain_text("extra pencil")
    heights = caption.evaluate("(p) => [p.clientHeight, parseFloat(getComputedStyle(p).lineHeight)]")
    assert heights[0] <= heights[1] * 2 + 1
    # Every border resizes in both directions while utilities stay in the same corner.
    hide = hud.get_by_role("button", name="Hide controls")
    def corner():
        r, h = hud.bounding_box(), hide.bounding_box()
        return (r["x"] + r["width"] - h["x"] - h["width"], h["y"] - r["y"])
    inset = corner()
    for edge in ("n", "e", "s", "w", "nw", "sw", "ne", "se"):
        dx = -24 if "w" in edge else 24 if "e" in edge else 0
        dy = -18 if "n" in edge else 18 if "s" in edge else 0
        for factor in (1, -1):
            box = hud.bounding_box()
            x = box["x"] + (1 if "w" in edge else box["width"] - 2 if "e" in edge else box["width"] / 2)
            y = box["y"] + (1 if "n" in edge else box["height"] - 2 if "s" in edge else box["height"] / 2)
            drag(page, x, y, factor * dx, factor * dy)
            after = hud.bounding_box()
            assert abs(after["width"] - box["width"] - factor * abs(dx)) < 2, edge
            assert abs(after["height"] - box["height"] - factor * abs(dy)) < 2, edge
            assert all(abs(a - b) < 2 for a, b in zip(inset, corner())), edge
    stop.click()
    page.mouse.move(15, 15)
    expect(idle).to_be_visible(timeout=7000)
    page.keyboard.press("Alt+Shift+F9")
    expect(stop).to_be_visible()
    expect(hud).to_contain_text("Notes")
    page.keyboard.press("Alt+Shift+F8")
    page.locator(".navitem[data-go=Settings]").click()
    option = page.get_by_role("checkbox", name="Collapse idle HUD to a green dot")
    expect(option).to_be_checked()
    option.uncheck()
    expect(start).to_be_visible()
    page.wait_for_function("studio.pending === 0")
    expect(start).to_be_visible()
    option.check()
    expect(idle).to_be_visible()


def check_lecture(page):
    page.set_viewport_size({"width": 900, "height": 650})
    page.get_by_role("button", name="Lecture", exact=True).click()
    page.keyboard.press("Alt+Shift+F8")
    hud = page.locator("#studio-hud")
    assert hud.bounding_box()["width"] == 540
    grip = hud.get_by_role("button", name="Move floating controls")
    grip.focus()
    grip.press("Shift+ArrowLeft")
    assert hud.bounding_box()["width"] == 528
    grip.press("ArrowUp")
    expect(grip).to_be_focused()
    # A native-scale narrow window must show the newest two lines, not clip the newest words.
    page.set_viewport_size({"width": 280, "height": 520})
    caption = hud.locator(".hudcaption")
    expect(caption).to_contain_text("far wall.")
    assert caption.evaluate("(p) => p.scrollTop > 0 && Math.abs(p.scrollHeight - p.scrollTop - p.clientHeight) <= 1")
    assert hud.bounding_box()["width"] == 280
    expect(grip).to_be_focused()
    hud.get_by_role("button", name="Hide controls").click()
    expect(hud).to_have_count(0)
    expect(page.locator(".capture .record")).to_have_text("Stop recording")
    page.locator(".toolbar [data-act=hud]").click()
    expect(hud.get_by_role("button", name="Stop recording", exact=True)).to_be_visible()
    page.set_viewport_size({"width": 900, "height": 650})
    assert hud.bounding_box()["width"] == 528
    page.keyboard.press("Alt+Shift+F8")


if __name__ == "__main__":
    url = argv[1] if len(argv) > 1 else (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=environ.get("PLAYWRIGHT_CHANNEL"), args=["--mute-audio"])
        for theme in ("light", "dark"):
            page = browser.new_page(color_scheme=theme, viewport={"width": 1280, "height": 850})
            errors = []
            page.on("pageerror", lambda err: errors.append(str(err)))
            page.goto(url)
            check(page)
            page.goto(url)
            check_lecture(page)
            assert not errors, errors
            page.close()
            print(f"PASS {theme}: idle dot, movement, capture, captions, resizing, shortcut and preference")
        browser.close()
