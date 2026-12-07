"""Check Home-click routing, clipboard fallback, and per-mode capture preferences in an isolated browser."""
import os
import re
import sys
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


URL = (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()


def check(browser, url, theme):
    page = browser.new_page(color_scheme=theme, viewport={"width": 1100, "height": 800}, reduced_motion="reduce")
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    # Do not overwrite the host clipboard; exercise the same browser write API and its rejection path.
    page.add_init_script("""window.copies = [];
        Object.defineProperty(navigator, 'clipboard', {value: {async writeText(text) {
          if (window.denyCopy) throw new Error('Clipboard denied');
          copies.push(text);
        }}});""")
    page.goto(url)
    home = page.locator("main")
    language = home.get_by_label("Recognition language")
    expect(language).to_be_visible(timeout=1500)
    language.select_option(label="French")
    home.get_by_role("button", name="Notes", exact=True).hover()
    expect(home.get_by_role("tooltip").filter(has_text="Markdown")).to_be_visible()
    home.locator('[data-go="Models"]').click()
    settings = page.locator("dialog[open]").first
    expect(settings.get_by_label("Recognition language")).to_have_value("French")
    settings.get_by_label("Recognition language").select_option(label="German")
    settings.locator('[data-settings-section="Audio routes"]').click()
    route_mode = settings.get_by_label("Configure routes for")
    route_mode.select_option(label="Dictation")
    expect(settings.get_by_label("Computer playback")).to_have_count(0)
    settings.get_by_label("USB microphone").check()
    settings.get_by_label("Laptop microphone").uncheck()
    route_mode.select_option(label="Lecture")
    settings.get_by_label("USB microphone").check()
    settings.get_by_label("Headphones playback").check()
    expect(settings.get_by_label("Computer playback")).to_be_checked()
    route_mode.select_option(label="Meeting")
    expect(settings.get_by_label("USB microphone")).not_to_be_checked()
    settings.locator('[data-settings-section="Engine"]').click()
    expect(settings).to_contain_text("CrispASR")
    expect(settings).to_contain_text("Not connected")
    page.keyboard.press("Escape")
    expect(language).to_have_value("German")
    expect(home).to_contain_text("USB microphone")
    page.clock.install()
    page.clock.pause_at(page.evaluate("Date.now()+1000"))
    field = home.get_by_label("Home transcript", exact=True)
    home.locator('[data-act="record"]').click()
    page.clock.run_for(1250)
    expect(field).to_have_value(re.compile("Let us meet"))
    before = field.input_value()
    page.get_by_role("button", name="Minimize to demo tray").click()
    page.clock.run_for(3000)
    page.get_by_role("button", name="Utterlane Dashboard").click()
    assert len(field.input_value()) > len(before)
    page.keyboard.press("Control+Space")
    page.clock.run_for(4100)
    result = field.input_value()
    assert page.evaluate("copies") == [result]
    expect(home).to_contain_text("Copied to clipboard")
    page.keyboard.press("Control+Space")
    page.clock.run_for(1200)
    page.keyboard.press("Control+Space")
    page.clock.run_for(4100)
    assert field.input_value() == result and page.evaluate("copies") == [result]
    page.evaluate("window.denyCopy = true")
    home.locator('[data-act="record"]').click()
    page.clock.run_for(1100)
    home.locator('[data-act="record"]').click()
    page.clock.run_for(4100)
    expect(home).to_contain_text("Clipboard unavailable")
    page.evaluate("window.denyCopy = false")
    home.get_by_role("button", name="Copy transcript", exact=True).click()
    assert page.evaluate("copies") == [result, field.input_value()]
    # Mid-take configuration changes affect only future recordings; navigate away for both delivery and copying.
    home.locator('[data-act="record"]').click()
    page.clock.run_for(1250)
    home.locator('[data-go="Audio routes"]').click()
    expect(settings.get_by_label("Configure routes for")).to_have_value("Dictation")
    settings.get_by_label("Bluetooth microphone").check()
    settings.get_by_label("USB microphone").uncheck()
    settings.locator('[data-settings-section="Models"]').click()
    settings.get_by_label("Recognition language").select_option(label="Portuguese")
    page.keyboard.press("Escape")
    page.locator('.navitem[data-go="History"]').click()
    page.clock.run_for(2500)
    page.keyboard.press("Control+Space")
    page.clock.run_for(4100)
    home.locator("#studio-record-list button").first.click()
    detail = page.locator("#modal-content")
    expect(detail).to_contain_text("USB microphone")
    expect(detail).to_contain_text("Language: German")
    expect(detail).not_to_contain_text("Bluetooth microphone")
    page.keyboard.press("Escape")
    page.locator('.navitem[data-go="Home"]').click()
    assert page.evaluate("copies.at(-1)") == field.input_value()
    expect(language).to_have_value("Portuguese")
    expect(home).to_contain_text("Bluetooth microphone")
    assert not errors, errors
    page.close()


if __name__ == "__main__":
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=os.getenv("PLAYWRIGHT_CHANNEL"), args=["--mute-audio"])
        for theme in ("light", "dark"):
            check(browser, sys.argv[1] if len(sys.argv) > 1 else URL, theme)
            print(f"PASS {theme}: language, routes, engine status, Home-only streaming and clipboard recovery")
        browser.close()
