"""Exercise theme selection through the browser mockup's ordinary Settings dialog."""
import os
import unittest
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


URL = os.getenv("MOCKUP_URL") or (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()


class ThemeTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        driver = sync_playwright().start()
        cls.addClassCleanup(driver.stop)
        cls.browser = driver.chromium.launch(channel=os.getenv("PLAYWRIGHT_CHANNEL"))
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        self.page = self.browser.new_page(color_scheme="light", viewport={"width": 1200, "height": 800})
        self.addCleanup(self.page.close)
        self.errors = []
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        self.settings = self.page.get_by_role("dialog", name="Settings", exact=True)
        self.choice = self.settings.get_by_role("combobox", name="Theme", exact=True)

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def open_settings(self):
        # The live companion commits a sign-in document, then immediately replaces it with the workspace.
        self.page.goto(URL, wait_until="commit")
        self.page.locator('.navitem[data-go="Settings"]').click()
        expect(self.choice).to_be_visible(timeout=1500)

    def palette(self, scheme):
        light = scheme == "light"
        paper = "rgb(255, 255, 255)" if light else "rgb(24, 36, 56)"
        background = "rgb(241, 245, 251)" if light else "rgb(14, 23, 39)"
        expect(self.page.locator("body")).to_have_css("background-color", background)
        for selector in ("#sidebar", ".toolbar", "#settings-dialog", "#modal", "#desk footer"):
            expect(self.page.locator(selector)).to_have_css("background-color", paper)
        expect(self.choice).to_have_css("color-scheme", scheme)
        expect(self.page.locator("meta[name=theme-color]")).to_have_attribute("content", "#F1F5FB" if light else "#0E1727")
        return self.page.locator(".brand-full").evaluate("el => getComputedStyle(el).backgroundImage")

    def test_system_and_overrides_reach_the_workspace_and_survive_reload(self):
        self.open_settings()
        expect(self.choice.locator("option")).to_have_text(["System", "Light", "Dark"])
        expect(self.choice).to_have_value("System")
        light_mark = self.palette("light")
        self.page.emulate_media(color_scheme="dark")
        dark_mark = self.palette("dark")
        self.assertNotEqual(light_mark, dark_mark)
        self.assertNotIn("none", (light_mark, dark_mark))

        cue = self.settings.get_by_label("Play a short cue")
        cue.uncheck()
        self.choice.focus()
        self.choice.select_option(label="Light")
        self.assertEqual(self.palette("light"), light_mark)
        expect(self.choice).to_be_focused()
        self.page.reload()
        expect(self.choice).to_have_value("Light")
        expect(cue).to_be_checked()
        self.assertEqual(self.palette("light"), light_mark)

        self.choice.select_option(label="Dark")
        self.page.emulate_media(color_scheme="light")
        self.assertEqual(self.palette("dark"), dark_mark)
        self.settings.get_by_role("button", name="Close settings").click()
        self.page.locator("[data-act=tray]").click()
        self.page.locator("#desk").get_by_role("button", name="Show HUD").click()
        hud = self.page.locator("#studio-hud")
        expect(hud).to_have_css("background-color", "rgb(24, 36, 56)")
        hud.locator('[data-go="Settings"]').click()
        self.choice.select_option(label="System")
        self.assertEqual(self.palette("light"), light_mark)
        self.page.emulate_media(color_scheme="dark")
        self.assertEqual(self.palette("dark"), dark_mark)
        self.assertEqual(self.page.evaluate("Object.values(localStorage)"), ["System"])

    def test_narrow_header_and_invalid_saved_choice(self):
        self.open_settings()
        self.choice.select_option(label="Dark")
        self.page.evaluate("localStorage.setItem(localStorage.key(0), 'unknown-theme')")
        self.page.set_viewport_size({"width": 360, "height": 640})
        self.page.reload()
        expect(self.choice).to_have_value("System")
        self.palette("light")
        header = self.settings.locator("header")
        self.assertEqual(header.inner_text().strip(), "Settings")
        self.assertLess(header.bounding_box()["height"], 52)
        expect(header.locator("img, picture")).to_have_count(0)
        self.assertEqual(header.evaluate("el => getComputedStyle(el, '::before').content"), "none")
        expect(self.choice).to_be_in_viewport()
        expect(self.settings.get_by_role("button", name="Close settings")).to_be_in_viewport()
        pane = self.settings.get_by_role("region")
        self.assertTrue(pane.evaluate("el => el.scrollWidth <= el.clientWidth"))
        self.settings.get_by_role("button", name="Close settings").click()
        expect(self.settings).to_be_hidden()

    def test_denied_storage_keeps_the_theme_usable(self):
        self.page.add_init_script("""Object.defineProperty(window, 'localStorage', {
          get() { throw new DOMException('Storage unavailable', 'SecurityError'); }
        });""")
        self.open_settings()
        self.choice.select_option(label="Dark")
        self.palette("dark")
        self.page.reload()
        expect(self.choice).to_have_value("System")
        self.palette("light")


if __name__ == "__main__":
    unittest.main(verbosity=2)
