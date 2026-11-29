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


def center(box):
    return box["x"] + box["width"] / 2, box["y"] + box["height"] / 2


def same_center(a, b):
    assert all(abs(p - q) < 1 for p, q in zip(center(a), center(b))), (a, b)


def viewport(page, width, height):
    page.set_viewport_size({"width": width, "height": height})
    # Chromium dispatches resize on its next layout frame, after set_viewport_size can return.
    page.evaluate("() => new Promise(requestAnimationFrame)")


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
    idle_box = hud.bounding_box()
    same_center(moved, idle_box)
    wave = hud.locator(".hud-wave > svg").bounding_box()
    label = hud.locator(".hud-mode").bounding_box()
    assert abs(center(wave)[1] - center(label)[1]) < 1
    assert wave["x"] + wave["width"] <= label["x"]
    assert idle_box["height"] <= start.bounding_box()["height"] + 16
    gear = hud.get_by_role("button", name="Settings", exact=True)
    expect(gear).to_have_attribute("title", "Settings")
    show_window = hud.get_by_role("button", name="Show main window")
    expect(show_window).to_be_visible(timeout=1500)
    assert not show_window.inner_text().strip()
    assert gear.bounding_box()["x"] < show_window.bounding_box()["x"] < hud.get_by_role("button", name="Hide controls").bounding_box()["x"]
    show_window.press("Enter")
    expect(page.locator("main")).to_be_focused()
    gear.click()
    settings = page.get_by_role("dialog", name="Settings", exact=True)
    expect(settings).to_be_visible()
    expect(settings.locator("[data-settings-section=General]")).to_have_attribute("aria-current", "page")
    page.keyboard.press("Escape")
    expect(gear).to_be_focused()
    hud.locator(".hud-mode").click()
    choices = hud.locator(".hud-extra")
    expect(choices.get_by_role("button", name="Lecture")).to_be_visible()
    assert hud.bounding_box()["height"] == idle_box["height"], "Mode choices enlarged the recording strip"
    choices.get_by_role("button", name="Dictation").click()
    flat_meter = hud.locator(".hud-wave > svg path").get_attribute("d")
    page.clock.install(time=1_800_000_000_000)
    page.clock.pause_at(1_800_000_010_000)
    start.click()
    stop = hud.get_by_role("button", name="Stop recording", exact=True)
    expect(stop).to_be_visible()
    before = hud.bounding_box()
    caption = hud.locator(".hudcaption")
    expect(caption).to_be_hidden()
    assert before["height"] == idle_box["height"]
    meter = hud.locator(".hud-wave > svg path")
    assert meter.get_attribute("d") != flat_meter
    page.clock.run_for(800)
    expect(caption).to_contain_text("Let us meet")
    assert hud.bounding_box()["height"] > before["height"]
    line_height = caption.evaluate("p => parseFloat(getComputedStyle(p).lineHeight)")
    assert abs(caption.bounding_box()["height"] - line_height) <= 1
    page.clock.run_for(4800)
    expect(caption).to_contain_text("field guide")
    assert abs(caption.bounding_box()["height"] - 2 * line_height) <= 1
    assert caption.bounding_box()["y"] >= wave["y"] + wave["height"]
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
    words = caption.inner_text()
    page.clock.run_for(400)
    expect(meter).to_have_attribute("d", flat_meter)
    expect(caption).to_be_visible()
    page.clock.run_for(5000)
    warning = hud.get_by_text("No sound detected, please check your microphone or audio capture settings.", exact=True)
    expect(warning).to_be_visible()
    expect(caption).to_have_text(words)
    page.clock.run_for(3000)
    expect(warning).to_be_visible()
    assert meter.get_attribute("d") != flat_meter
    page.clock.run_for(800)
    expect(warning).to_be_hidden()
    expect(caption).to_be_visible()
    assert caption.inner_text() != words
    stop.click()
    page.mouse.move(15, 15)
    page.clock.run_for(4500)
    expect(idle).to_be_visible(timeout=7000)
    page.keyboard.press("Alt+Shift+F9")
    expect(stop).to_be_visible()
    expect(hud).to_contain_text("Notes")
    page.keyboard.press("Control+Space")
    page.locator(".navitem[data-go=Settings]").click()
    page.locator("[data-settings-section='Floating controls']").click()
    option = page.get_by_role("checkbox", name="Collapse idle HUD to a green dot")
    expect(option).to_be_checked()
    option.uncheck()
    page.keyboard.press("Escape")
    expect(start).to_be_visible()
    page.clock.run_for(4100)
    page.wait_for_function("studio.pending === 0")
    expect(start).to_be_visible()
    page.locator(".navitem[data-go=Settings]").click()
    page.locator("[data-settings-section='Floating controls']").click()
    option.check()
    page.keyboard.press("Escape")
    page.clock.run_for(400)
    expect(idle).to_be_visible()


def check_lecture(page):
    viewport(page, 900, 650)
    page.locator(".modeitem[data-mode=Lecture]").click()
    page.clock.install()
    page.keyboard.press("Control+Space")
    hud = page.locator("#studio-hud")
    assert hud.bounding_box()["width"] == 540
    grip = hud.get_by_role("button", name="Move floating controls")
    grip.focus()
    grip.press("Shift+ArrowLeft")
    assert hud.bounding_box()["width"] == 528
    grip.press("ArrowUp")
    expect(grip).to_be_focused()
    # A native-scale narrow window must show the newest two lines, not clip the newest words.
    viewport(page, 280, 520)
    caption = hud.locator(".hudcaption")
    page.clock.run_for(21000)
    expect(caption).to_contain_text("far wall.")
    assert caption.evaluate("(p) => p.scrollTop > 0 && Math.abs(p.scrollHeight - p.scrollTop - p.clientHeight) <= 1")
    assert hud.bounding_box()["width"] == 280
    expect(grip).to_be_focused()
    hud.get_by_role("button", name="Hide controls").click()
    expect(hud).to_have_count(0)
    assert page.evaluate("studio.live"), "Hiding the HUD stopped capture"
    page.locator(".toolbar [data-act=hud]").click()
    expect(hud.get_by_role("button", name="Stop recording", exact=True)).to_be_visible()
    viewport(page, 900, 650)
    assert hud.bounding_box()["width"] == 528
    page.keyboard.press("Control+Space")


def check_tray_restore(page):
    page.get_by_role("button", name="History", exact=True).click()
    viewport(page, 390, 720)
    page.clock.install()
    page.keyboard.press("Control+Space")
    page.get_by_role("button", name="Minimize to demo tray").click()
    page.clock.run_for(11000)
    hud = page.locator("#studio-hud")
    expect(hud.locator(".hud-warning")).to_be_visible()
    expect(hud.locator(".hudcaption")).to_be_visible()
    box = hud.bounding_box()
    assert abs(box["width"] - 390) <= 1
    assert box["y"] + box["height"] <= page.locator("#desk footer").bounding_box()["y"] + 1, "HUD covers the tray footer"
    hud.get_by_role("button", name="Show main window").click(timeout=2500)
    expect(page.locator("main")).to_be_focused()
    expect(page.locator("main h1")).to_have_text("History")
    expect(hud.get_by_role("button", name="Stop recording")).to_be_visible()
    page.keyboard.press("Control+Space")


def check_scale(page):
    viewport(page, 1600, 900)
    scale = page.get_by_role("combobox", name="HUD scale")
    hud = page.locator("#studio-hud")
    dot = hud.get_by_role("button", name="Expand floating controls")
    grip = hud.get_by_role("button", name="Move floating controls")
    label = hud.locator(".hud-mode span")
    icon = grip.locator("svg")
    settings = hud.get_by_role("button", name="Settings", exact=True)

    def set_scale(percent):
        page.locator(".navitem[data-go=Settings]").click()
        page.locator("[data-settings-section='Floating controls']").click()
        scale.select_option(label=f"{percent}%")
        page.keyboard.press("Escape")
        page.mouse.move(5, 5)

    def reopen():
        expect(dot).to_be_visible()
        previous = dot.bounding_box()
        dot.hover()
        expect(grip).to_be_visible()
        same_center(previous, hud.bounding_box())

    def collapse():
        previous = hud.bounding_box()
        page.mouse.move(5, 5)
        expect(dot).to_be_visible()
        same_center(previous, dot.bounding_box())

    # Compare physical boxes, not CSS font sizes, to catch transforms that only scale the shell.
    for percent in (100, 50, 300, 150):
        set_scale(percent)
        reopen()
        sizes = [element.bounding_box()[axis] for element, axis in
                 ((hud, "width"), (hud, "height"), (icon, "height"), (label, "width"), (grip, "height"), (settings, "width"), (settings.locator("svg"), "height"))]
        assert abs(center(settings.bounding_box())[1] - center(grip.bounding_box())[1]) <= 1
        if percent == 100:
            baseline = sizes
        for measured, original in zip(sizes, baseline):
            assert abs(measured - original * percent / 100) <= 1, (percent, sizes, baseline)
        collapse()

    reopen()
    grip.focus()
    before = hud.bounding_box()
    grip.press("Shift+ArrowLeft")
    grip.press("Shift+ArrowDown")
    after = hud.bounding_box()
    assert abs(after["width"] - before["width"] + 12) < 1
    assert abs(after["height"] - before["height"] - 12) < 1
    # Transfer keyboard focus away without changing the HUD settings.
    page.locator("#content").focus()
    collapse()
    reopen()
    box = hud.bounding_box()
    drag(page, box["x"] + box["width"] - 2, center(box)[1], -box["width"] + 20, 0)
    assert abs(hud.bounding_box()["width"] - 260 * 1.5) < 1
    minimum = hud.bounding_box()
    work_area = page.locator(".bodypane").bounding_box()
    right = work_area["x"] + work_area["width"]
    # Release inside the last viewport pixel. Releasing off-screen legitimately collapses an idle HUD before the next drag.
    right_handle = minimum["x"] + minimum["width"] - 2
    drag(page, right_handle, center(minimum)[1], right - 1 - right_handle, 0)
    maximum = hud.bounding_box()
    assert abs(maximum["x"] - minimum["x"]) < 1 and abs(maximum["x"] + maximum["width"] - right) < 1
    x, y = center(grip.bounding_box())
    drag(page, x, y, 1599 - x, 899 - y)
    clamped = hud.bounding_box()
    assert abs(clamped["y"] + clamped["height"] - 900) <= 1
    assert abs(clamped["x"] + clamped["width"] - right) <= 1
    collapse()
    reopen()
    box = hud.bounding_box()
    drag(page, center(box)[0], box["y"] + 1, 0, -900)
    tallest = hud.bounding_box()
    assert abs(tallest["height"] - 900) < 1 and abs(tallest["y"]) < 1
    collapse()
    reopen()
    drag(page, center(tallest)[0], tallest["y"] + 1, 0, 900)
    assert abs(hud.bounding_box()["height"] - baseline[1] * 1.5) < 1

    # A high preference in a small work area must still leave every tool visible and hit-testable.
    collapse()
    set_scale(300)
    viewport(page, 280, 520)
    reopen()
    bounds = hud.bounding_box()
    assert 0 <= bounds["x"] and bounds["x"] + bounds["width"] <= 280.01
    assert 0 <= bounds["y"] and bounds["y"] + bounds["height"] <= 520.01
    assert hud.locator(".hud-wave > svg").bounding_box()["width"] > 0
    mode = hud.locator(".hud-mode").bounding_box()
    first_utility = hud.get_by_role("button", name="Recent transcripts").bounding_box()
    assert mode["x"] + mode["width"] <= first_utility["x"], "Mode label overlaps right-side utilities at minimum width"
    for button in hud.locator(".hud-bar button").all():
        button.click(trial=True)
    collapse()
    viewport(page, 600, 115)
    page.clock.install(time=1_800_000_000_000)
    page.clock.pause_at(1_800_000_010_000)
    page.keyboard.press("Control+Space")
    page.clock.run_for(11000)
    warning = hud.get_by_text("No sound detected, please check your microphone or audio capture settings.", exact=True)
    expect(warning).to_be_visible()
    output = hud.locator(".hud-output")
    assert output.evaluate("e => e.scrollHeight <= e.clientHeight + 1"), "Short work area clips the warning"
    hud.get_by_role("button", name="Stop recording").click()


if __name__ == "__main__":
    url = argv[1] if len(argv) > 1 else (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=environ.get("PLAYWRIGHT_CHANNEL"), args=["--mute-audio"])
        for theme in ("light", "dark"):
            for scenario in (check, check_lecture, check_scale, check_tray_restore):
                page = browser.new_page(color_scheme=theme, viewport={"width": 1280, "height": 850})
                errors = []
                page.on("pageerror", lambda err: errors.append(str(err)))
                page.goto(url)
                scenario(page)
                assert not errors, errors
                page.close()
                print(f"PASS {theme}: {scenario.__name__}", flush=True)
        browser.close()
