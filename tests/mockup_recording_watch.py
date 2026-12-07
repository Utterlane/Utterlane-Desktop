"""Verify recording awareness without waiting hours or sending OS notifications to the test host."""
from os import environ
from pathlib import Path
from sys import argv

from playwright.sync_api import expect, sync_playwright


WARNING = "No sound detected, please check your microphone or audio capture settings."
QUALITY = "Microphone or captured audio volume is low or silent, please increase volume or get closer to improve transcription quality."
URL = (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()


def check(browser, url, permission, *, check_signal=True):
    page = browser.new_page(reduced_motion="reduce")
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.add_init_script("""(permission => {
      window.notices = [];
      window.Notification = class {
        static permission = permission;
        constructor(title, options) { notices.push({title, ...options}); }
        close() {}
      };
    })('%s');""" % permission)
    page.goto(url)
    page.get_by_role("heading", name="Home", exact=True).wait_for()
    page.clock.install(time=1_800_000_000_000)
    page.clock.pause_at(1_800_000_010_000)
    if check_signal:
        check_shortcuts(page)
    page.locator(".navitem[data-go=Settings]").click()
    page.locator("[data-settings-section='Recording reminders']").click()
    option = page.get_by_role("checkbox", name="Remind me every hour while recording")
    expect(option).to_be_checked(timeout=1500)
    page.keyboard.press("Escape")
    if check_signal:
        check_silence(page)
    check_reminders(page, option, permission)
    assert not errors, errors
    page.close()


def check_shortcuts(page):
    page.evaluate("window.addEventListener('keydown', event => { window.shortcutConsumed = event.defaultPrevented; })")
    for chord in ("Alt+Shift+F8", "Alt+Shift+F10", "Control+Shift+Space", "Control+Alt+Space", "Meta+Control+Space", "Space"):
        page.keyboard.press(chord)
        assert not page.evaluate("shortcutConsumed"), chord
        assert not page.evaluate("studio.live"), chord
    page.keyboard.down("Control")
    page.keyboard.down("Space")
    assert page.evaluate("studio.live"), "Ctrl+Space did not start the take"
    page.keyboard.down("Space")  # A held key produces another keydown with repeat=true.
    assert page.evaluate("studio.live"), "Holding the shortcut stopped the take"
    page.keyboard.up("Space")
    page.keyboard.up("Control")
    page.keyboard.press("Control+Space")
    assert not page.evaluate("studio.live")
    page.clock.run_for(4200)
    page.keyboard.press("Alt+Shift+v")
    expect(page.get_by_role("dialog")).to_contain_text("Recent transcripts")
    page.keyboard.press("Escape")


def check_silence(page):
    hud = page.locator("#studio-hud")
    warning = hud.locator(".hud-warning")
    caption = hud.locator(".hudcaption")
    for mode in ("Dictation", "Notes", "Meeting", "Lecture", "Agentic"):
        page.locator(f".modeitem[data-mode={mode}]").click()
        page.keyboard.press("Control+Space")
        hud.get_by_role("button", name="Settings", exact=True).click()
        page.locator("[data-settings-section='Capture modes']").click()
        volume = page.get_by_role("combobox", name="Sample volume", exact=True)
        decoding = page.get_by_role("combobox", name="Sample decoding", exact=True)
        decoding.select_option(label="Pause phrases")
        volume.select_option(label="Normal")
        page.clock.run_for(4999)
        expect(warning).to_be_hidden()
        page.clock.run_for(1)
        expect(warning).to_have_text(WARNING)
        expect(warning).to_be_visible()
        volume.select_option(label="Low")
        expect(warning).to_have_text(WARNING)
        decoding.select_option(label="Deliver phrases")
        page.clock.run_for(800)
        page.keyboard.press("Escape")
        expect(hud.get_by_role("button", name="Stop recording")).to_be_visible()
        expect(warning).to_have_text(QUALITY)
        expect(warning).to_be_visible()
        expect(caption).to_be_visible()
        first = caption.inner_text()
        assert first.strip(), mode
        page.clock.run_for(1200)
        assert caption.inner_text() != first, mode
        hud.get_by_role("button", name="Settings", exact=True).click()
        page.locator("[data-settings-section='Capture modes']").click()
        decoding.select_option(label="Pause phrases")
        page.clock.run_for(3000)
        volume.select_option(label="Normal")
        expect(warning).to_be_hidden()
        page.clock.run_for(1999)  # Last decoded phrase, not the start of the take or the change in volume.
        expect(warning).to_be_hidden()
        page.clock.run_for(1)
        expect(warning).to_have_text(WARNING)
        expect(warning).to_be_visible()
        volume.select_option(label="Silent")
        volume.select_option(label="Normal")
        expect(warning).to_be_visible()
        expect(warning).to_have_text(WARNING)
        page.keyboard.press("Escape")
        expect(hud.get_by_role("button", name="Stop recording", exact=True)).to_be_visible()
        page.keyboard.press("Control+Space")
        expect(warning).to_be_hidden()
        page.mouse.move(0, 0)
        page.locator("#content").focus()
        page.clock.run_for(4500)


def check_reminders(page, option, permission):
    page.keyboard.press("Control+Space")
    page.locator("#studio-hud").get_by_role("button", name="Hide controls").click()
    page.locator("[data-act=tray]").click()
    page.clock.fast_forward(3_599_999)
    assert page.evaluate("notices.length") == 0
    page.clock.run_for(1)
    if permission == "granted":
        assert page.evaluate("notices.length") == 1
        assert "1 hour" in page.evaluate("notices[0].body")
    else:
        expect(page.locator("#recording-reminder")).to_contain_text("1 hour")
        expect(page.locator("#recording-reminder")).to_be_visible()
    page.clock.fast_forward(3_600_000)
    if permission == "granted":
        assert page.evaluate("notices.length") == 2
        assert "2 hours" in page.evaluate("notices[1].body")
    page.get_by_role("button", name="Utterlane Dashboard").click()
    page.locator(".navitem[data-go=Settings]").click()
    page.locator("[data-settings-section='Recording reminders']").click()
    option.uncheck()
    page.clock.fast_forward(3_600_000)
    count = 2 if permission == "granted" else 0
    assert page.evaluate("notices.length") == count
    expect(page.locator("#recording-reminder")).to_be_hidden()
    option.check()
    assert page.evaluate("notices.length") == count
    page.clock.fast_forward(7_200_000)  # Resume after missing two boundaries: one current reminder, no burst.
    if permission == "granted":
        count += 1
        assert page.evaluate("notices.length") == count
        assert "5 hours" in page.evaluate("notices.at(-1).body")
    else:
        expect(page.locator("#recording-reminder")).to_contain_text("5 hours")
    page.keyboard.press("Control+Space")
    page.clock.fast_forward(7_200_000)
    assert page.evaluate("notices.length") == count
    expect(page.locator("#recording-reminder")).to_be_hidden()
    page.get_by_role("button", name="Test recording reminder").click()
    if permission == "granted":
        assert "test" in page.evaluate("notices.at(-1).body")
    else:
        panel = page.locator("#recording-reminder")
        page.keyboard.press("Escape")
        expect(panel).to_contain_text("test")
        expect(panel.get_by_role("button", name="Stop recording")).to_be_hidden()
        panel.get_by_role("button", name="Dismiss").click()
        expect(panel).to_be_hidden()


if __name__ == "__main__":
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=environ.get("PLAYWRIGHT_CHANNEL"), args=["--mute-audio"])
        for state in ("granted", "denied"):
            check(browser, argv[1] if len(argv) > 1 else URL, state, check_signal=state == "granted")
            print(f"PASS {state}: hourly reminders, sleep, disable and stop")
        print("PASS focused shortcuts and all five modes: first/last word deadlines, independent sample volume, and visible low-volume captions")
        browser.close()
