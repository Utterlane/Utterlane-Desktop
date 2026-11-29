"""Verify recording awareness without waiting hours or sending OS notifications to the test host."""
from os import environ
from pathlib import Path
from sys import argv

from playwright.sync_api import expect, sync_playwright


WARNING = "No sound detected, please check your microphone or audio capture settings."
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
    page.locator(".navitem[data-go=Settings]").click()
    option = page.get_by_role("checkbox", name="Remind me every hour while recording")
    expect(option).to_be_checked(timeout=1500)
    page.locator(".navitem[data-go=Home]").click()
    if check_signal:
        check_silence(page)
    check_reminders(page, option, permission)
    assert not errors, errors
    page.close()


def check_silence(page):
    for mode in ("Dictation", "Notes", "Meeting", "Lecture", "Agentic"):
        page.locator(f".modeitem[data-mode={mode}]").click()
        page.keyboard.press("Alt+Shift+F8")
        hud = page.locator("#studio-hud")
        warning = hud.get_by_text(WARNING, exact=True)
        page.clock.run_for(10_999)  # Six seconds of sample sound, then 4.999 seconds silent.
        assert not warning.is_visible(), mode
        page.clock.run_for(1)
        expect(warning).to_be_visible()
        page.clock.run_for(3000)  # Input returns at t=14; no new ASR words are needed to clear it.
        assert not warning.is_visible(), mode
        page.keyboard.press("Alt+Shift+F8")
        page.clock.run_for(4200)

    # Move the silence independently of the scripted pause. A moment of sound restarts the five-second clock.
    page.locator(".navitem[data-go='Capture modes']").click()
    page.keyboard.press("Alt+Shift+F8")
    page.get_by_role("button", name="Silence sample input").click()
    page.clock.run_for(4900)
    page.get_by_role("button", name="Restore sample sound").click()
    page.clock.run_for(300)
    page.get_by_role("button", name="Silence sample input").click()
    page.clock.run_for(4999)
    assert not warning.is_visible()
    page.clock.run_for(1)
    expect(warning).to_be_visible()
    page.get_by_role("button", name="Restore sample sound").click()
    assert not warning.is_visible()
    page.keyboard.press("Alt+Shift+F8")
    page.clock.run_for(4200)


def check_reminders(page, option, permission):
    page.keyboard.press("Alt+Shift+F8")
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
    page.locator("[data-act=restore]").click()
    page.locator(".navitem[data-go=Settings]").click()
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
    page.keyboard.press("Alt+Shift+F8")
    page.clock.fast_forward(7_200_000)
    assert page.evaluate("notices.length") == count
    expect(page.locator("#recording-reminder")).to_be_hidden()
    page.get_by_role("button", name="Test recording reminder").click()
    if permission == "granted":
        assert "test" in page.evaluate("notices.at(-1).body")
    else:
        panel = page.locator("#recording-reminder")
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
        print("PASS all five capture modes: silence boundary, sound returning, and interrupted quiet periods")
        browser.close()
